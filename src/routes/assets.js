import crypto from 'node:crypto';
import express from 'express';
import { ProjectOwnershipError } from '../services/project-directory-ownership.js';
import { ReleaseValidationError } from '../services/release-service.js';
import { UNCATEGORIZED } from '../native/asset-action-client.js';
import { assetDeleteReviewToken, assetReviewToken, isAssetDeleteReviewToken } from '../services/asset-delete-review.js';
import { assetTagReviewToken } from '../services/asset-tag-service.js';
import { PRIMARY_IMAGE_ERROR_CODES } from '../services/project-primary-image-service.js';
import { BOOK_PRIMARY_IMAGE_ERROR_CODES } from '../services/book-primary-image-service.js';
import { AUTO_RENAME_ERROR_CODES } from '../native/auto-rename-client.js';
import { retainAdmittedWork } from '../services/admitted-request-work.js';
import {
  AssetCategoryValidationError,
  parseEnabledField,
} from '../services/asset-category-validation.js';
import { CatalogueChangeError } from '../native/catalogue-changes.js';
import { describeChangeFailure, handlePageDefaultsPost } from './page-defaults.js';
import { PageDefaultValidationError } from '../services/page-defaults-service.js';
import {
  buildAssetBrowserQueryString,
  isPrimaryImageAssetUsable,
} from '../services/workflow-query-service.js';
import { buildAssetRevisionToken, classifyPreviewable } from '../services/preview-service.js';
import { projectImagePresentationPolicy } from '../services/project-image-policy.js';
import { presentWorkflowJson } from '../services/workflow-json-presenter.js';
import { isProjectArchived } from '../services/project-state.js';
import { buildOpenLocallyUri } from '../util/open-locally.js';
import {
  ASSET_ACTION_NOTICE_MESSAGES,
  ASSET_BROWSER_CONTEXT_FIELDS,
  ASSET_PAGE_DEFAULTS_PAGE,
  ASSET_PRESENTATION_OPTIONS,
  PROJECT_ASSETS_NOTICES,
  buildAssetBrowserPageData,
  buildAssetsRedirectUrl,
  buildBrowserRenderModel,
  buildCanonicalContextQuery,
  createNotFound,
  describeAutoRenameSuccess,
  enrichProjectAssetsForRender,
  getNsfwFilterSettingsService,
  getOpenLocallySettingsService,
  getPageDefaultsService,
  getProjectAssetsInheritedFilterDefaults,
  buildProjectAssetsDefaultOptionCatalogues,
  isEnhancedAssetRequest,
  parseCanonicalPositiveId,
  parseId,
  readProjectAssetsReturnUrl,
  readProjectAssetsReturnQuery,
  renderProjectAssetsPage,
  resolveAssetBrowserPresentation,
  resolveProjectAssetsScopedDefaults,
} from './project-assets-shared.js';
import { asyncRoute } from './async-route.js';
import { requestSignal } from './request-signal.js';
import { refusesAuthority } from '../native/request-authority.js';






// The complete set of hidden fields the browser's filter/scan/bulk forms
// round-trip so a POST can rebuild the exact same normalized GET context.
// Same key set as ASSET_BROWSER_QUERY_KEYS — kept as a separate constant so
// the intent (form field allowlist vs. URL query allowlist) stays clear at
// each call site even though the values are identical today.

const ASSET_RENAME_ORIGINS = new Set(['assets', 'viewer']);

// WP3: the operations POST /projects/:id/assets/defaults accepts. A request
// without an intent keeps the pre-WP3 full-save meaning.
const PROJECT_ASSETS_DEFAULTS_INTENTS = Object.freeze({
  save: 'save',
  activateScope: 'activate-scope',
});

function validateProjectAssetsDefaultsScope({ rawBody }) {
  const scope = rawBody.scope;
  const selectedScope = scope === undefined || scope === 'global'
    ? 'global'
    : (scope === 'project' ? 'project' : null);

  if (selectedScope === null) {
    throw new PageDefaultValidationError({
      scope: 'Choose either Global or Project-only defaults.',
    });
  }

  const loadedScope = rawBody.loadedScope;
  if (loadedScope === undefined && selectedScope === 'global') return { scope: selectedScope };

  if (loadedScope !== 'global' && loadedScope !== 'project') {
    throw new PageDefaultValidationError({
      scope: 'The loaded defaults scope is invalid. Reload the page before saving.',
    });
  }

  if (loadedScope !== selectedScope) {
    throw new PageDefaultValidationError({
      scope: 'The selected defaults scope does not match the loaded values. Reload the page before saving.',
    });
  }

  return { scope: selectedScope };
}

const REMOVE_MISSING_ASSETS_ERROR_STATUS = Object.freeze({
  PROJECT_NOT_FOUND: 404,
  PROJECT_ARCHIVED: 409,
  PROJECT_BUSY: 409,
  REMOVE_MISSING_DATABASE_OPERATION_FAILED: 500,
});

const REMOVE_MISSING_NOT_AUTHORIZED = 'This page is no longer allowed to remove records. Reload it and try again.';

const REMOVE_MISSING_ASSETS_ERROR_MESSAGES = Object.freeze({
  PROJECT_ARCHIVED: 'This project is archived and read-only.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  REMOVE_MISSING_DATABASE_OPERATION_FAILED: 'Missing asset records could not be removed. Please try again.',
});

const AUTO_RENAME_ERROR_STATUS = Object.freeze({
  [AUTO_RENAME_ERROR_CODES.INVALID_PROJECT_ID]: 404,
  [AUTO_RENAME_ERROR_CODES.PROJECT_NOT_FOUND]: 404,
  [AUTO_RENAME_ERROR_CODES.PROJECT_ARCHIVED]: 409,
  [AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED]: 422,
  [AUTO_RENAME_ERROR_CODES.CATEGORY_INVALID]: 422,
  [AUTO_RENAME_ERROR_CODES.CATEGORY_DISABLED]: 409,
  [AUTO_RENAME_ERROR_CODES.CATEGORY_EMPTY]: 422,
  [AUTO_RENAME_ERROR_CODES.ORDER_INVALID]: 422,
  [AUTO_RENAME_ERROR_CODES.PROJECT_BUSY]: 409,
  [AUTO_RENAME_ERROR_CODES.PROJECT_DIRECTORY_UNSAFE]: 500,
  [AUTO_RENAME_ERROR_CODES.PROJECT_OWNERSHIP_UNAVAILABLE]: 409,
  [AUTO_RENAME_ERROR_CODES.DATABASE_ERROR]: 500,
  [AUTO_RENAME_ERROR_CODES.FILESYSTEM_INSPECTION_FAILED]: 500,
  [AUTO_RENAME_ERROR_CODES.STALE_PLAN]: 409,
  [AUTO_RENAME_ERROR_CODES.PLAN_BLOCKED]: 409,
  [AUTO_RENAME_ERROR_CODES.NO_CHANGES]: 409,
  [AUTO_RENAME_ERROR_CODES.AUTO_RENAME_FAILED]: 500,
  [AUTO_RENAME_ERROR_CODES.AUTO_RENAME_RECOVERY_REQUIRED]: 500,
  [AUTO_RENAME_ERROR_CODES.NATIVE_PATH_PENDING]: 409,
});

// Refused before anything was touched: a file the action would change is one
// recovery still has to settle.
const NATIVE_PATH_PENDING_MESSAGE = 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.';

const AUTO_RENAME_NOT_AUTHORIZED = 'This page is no longer allowed to rename the project\'s files. Reload it and try again. Nothing was renamed.';

const AUTO_RENAME_PREVIEW_MESSAGES = Object.freeze({
  [AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED]: 'Choose one concrete category before previewing Auto Rename.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_INVALID]: 'The selected Auto Rename category is invalid or unavailable.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_DISABLED]: 'The selected category is disabled and cannot be renamed.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_EMPTY]: 'The selected category contains no assets to rename.',
  [AUTO_RENAME_ERROR_CODES.ORDER_INVALID]: 'The submitted Auto Rename order must contain every category asset exactly once.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_ARCHIVED]: 'This project is archived and read-only.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_BUSY]: 'Another project operation is already in progress. Try again.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_DIRECTORY_UNSAFE]: 'Auto Rename preview could not access the project directory. Please try again.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_OWNERSHIP_UNAVAILABLE]: 'Auto Rename preview could not verify that the project folder belongs to this project.',
  [AUTO_RENAME_ERROR_CODES.DATABASE_ERROR]: 'Auto Rename preview could not be generated. Please try again.',
  [AUTO_RENAME_ERROR_CODES.FILESYSTEM_INSPECTION_FAILED]: 'Auto Rename preview could not inspect the project files. Please try again.',
});

const AUTO_RENAME_APPLY_MESSAGES = Object.freeze({
  [AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED]: 'The Auto Rename category is no longer available. Review the category again.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_INVALID]: 'The Auto Rename category is no longer available. Review the category again.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_DISABLED]: 'The Auto Rename category is now disabled. Review the category again.',
  [AUTO_RENAME_ERROR_CODES.CATEGORY_EMPTY]: 'The Auto Rename category is now empty. Review the category again.',
  [AUTO_RENAME_ERROR_CODES.ORDER_INVALID]: 'The Auto Rename preview order is no longer current. Review the category again.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_ARCHIVED]: 'This project is archived and read-only.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_BUSY]: 'Another project operation is already in progress. Try again.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_DIRECTORY_UNSAFE]: 'Auto Rename could not be applied. Please try again.',
  [AUTO_RENAME_ERROR_CODES.PROJECT_OWNERSHIP_UNAVAILABLE]: 'Auto Rename could not verify that the project folder belongs to this project. No files were renamed.',
  [AUTO_RENAME_ERROR_CODES.DATABASE_ERROR]: 'Auto Rename could not be applied. Please try again.',
  [AUTO_RENAME_ERROR_CODES.FILESYSTEM_INSPECTION_FAILED]: 'Auto Rename could not be applied. Please try again.',
  [AUTO_RENAME_ERROR_CODES.STALE_PLAN]: 'The rename preview is no longer current. Review the selected files again.',
  [AUTO_RENAME_ERROR_CODES.PLAN_BLOCKED]: 'Auto Rename could not be applied because one or more files are blocked.',
  [AUTO_RENAME_ERROR_CODES.NO_CHANGES]: 'Auto Rename has no changes to apply.',
  [AUTO_RENAME_ERROR_CODES.AUTO_RENAME_FAILED]: 'Auto Rename failed. No files were renamed.',
  [AUTO_RENAME_ERROR_CODES.AUTO_RENAME_RECOVERY_REQUIRED]: 'Auto Rename could not fully restore the project files. Review the project directory before trying again.',
  [AUTO_RENAME_ERROR_CODES.NATIVE_PATH_PENDING]: NATIVE_PATH_PENDING_MESSAGE,
});

const AUTO_RENAME_BLOCK_REASON_MESSAGES = Object.freeze({
  missing: 'The file is missing at the last scan or is not present on disk.',
  'unsupported-source': 'The source is not a regular file that can be renamed safely.',
  'invalid-name': 'The generated filename is not safe for this project.',
  uncategorized: 'The asset is not assigned to a category.',
  'category-unavailable': 'The assigned category is no longer available for this project.',
  'category-disabled': 'The assigned category is disabled.',
  'invalid-category': 'The assigned category cannot be used for safe file naming.',
  'duplicate-destination': 'Multiple selected assets would receive the same destination.',
  'database-conflict': 'The generated destination is already recorded for another asset.',
  'case-conflict': 'The generated destination conflicts with an existing path.',
  'filesystem-conflict': 'The generated destination is occupied on disk.',
});
// Why Core did not scan a project whose folder is not proven its own. The
// texts are the ones every ownership refusal has.
const SCAN_OWNERSHIP_REFUSALS = new Set([
  'UNBOUND', 'PROJECT_DIRECTORY_INVALID', 'PROJECT_DIRECTORY_MISSING', 'PROJECT_DIRECTORY_UNREADABLE', 'MARKER_MISSING',
  'MARKER_UNSAFE', 'MARKER_UNREADABLE', 'MARKER_MALFORMED', 'MARKER_MISMATCH', 'IDENTITY_CHANGED',
]);
const SCAN_OUTCOME_UNKNOWN = Object.freeze({
  status: 503, code: 'SCAN_OUTCOME_UNKNOWN', notice: 'unknown',
  message: 'The scan ended without reporting its result, so what it changed is unknown. Scan the project again.',
});
const SCAN_UNAVAILABLE = Object.freeze({
  status: 503, code: 'SCAN_UNAVAILABLE', notice: 'unavailable', message: 'The scan could not be completed right now. Try again in a moment.',
});
const SCAN_FAILURES = new Map([
  ['PROJECT_NOT_FOUND', { status: 404, code: 'PROJECT_NOT_FOUND', message: 'Project not found.' }],
  ['ARCHIVED_SCAN', { status: 409, code: 'PROJECT_ARCHIVED', notice: 'archived', message: 'This project is archived and read-only.' }],
  ['SCAN_UNREADABLE', {
    status: 500, code: 'SCAN_UNREADABLE', notice: 'filesystem', message: 'Some project files could not be read, so the asset index was not changed.',
  }],
  ['SCAN_CAPACITY_EXCEEDED', {
    status: 503, code: 'SCAN_CAPACITY_EXCEEDED', notice: 'capacity',
    message: 'This scan needs more memory than is available, so the asset index was not changed. Try again when other work has finished.',
  }],
  // Refused before anything was admitted.
  ['native_busy', {
    status: 503, code: 'SCAN_BUSY', notice: 'busy', message: 'CreatorCrate is busy, so the project was not scanned. Try again shortly.', retryAfter: 1,
  }],
  ['SCAN_OUTCOME_UNKNOWN', SCAN_OUTCOME_UNKNOWN],
  ['interrupted', SCAN_OUTCOME_UNKNOWN],
  ['outcome_unavailable', SCAN_OUTCOME_UNKNOWN],
  ['SCAN_DATABASE_FAILED', SCAN_UNAVAILABLE],
  ['SCAN_STOPPED', SCAN_UNAVAILABLE],
  ['SCAN_INTERRUPTED', SCAN_UNAVAILABLE],
  ['not_executed', SCAN_UNAVAILABLE],
  ['native_unavailable', SCAN_UNAVAILABLE],
]);

/** How a scan that threw `err` is told: never by an internal message. */
function describeScanFailure(err) {
  if (refusesAuthority(err)) {
    return { status: 403, code: 'SCAN_NOT_AUTHORIZED', message: 'This page is no longer allowed to scan the project. Reload it and try again.' };
  }
  if (SCAN_OWNERSHIP_REFUSALS.has(err?.code)) {
    // A state conflict, never an empty successful scan.
    return { status: 409, code: 'PROJECT_OWNERSHIP_UNAVAILABLE', notice: 'filesystem', message: new ProjectOwnershipError(err.code).message };
  }
  return SCAN_FAILURES.get(err?.code)
    ?? { status: 500, code: 'SCAN_FAILED', notice: 'filesystem', message: 'Project scan failed.' };
}

/**
 * Create an assets router mounted at /projects.
 *
 * Routes:
 *   GET  /projects/:id/assets — Asset listing page
 *   GET  /projects/:projectId/assets/:assetId — Asset viewer page
 *   POST /projects/:projectId/assets/:assetId/delete — Permanently delete the viewed asset
 *   POST /projects/:id/scan  — Trigger a scan
 *   POST /projects/:id/scan/manual — The user's manual scan
 *   POST /projects/:id/assets/add-to-release — Bulk-add selected present assets to one release
 *   POST /projects/:id/assets/create-release — Open a release form for selected present assets
 *   POST /projects/:id/assets/move-selected — Batch-move selected present assets to a category
 *   POST /projects/:id/assets/copy-selected — Batch-copy selected present assets to a category
 *   POST /projects/:id/assets/delete-selected — Permanently delete selected present assets
 *   POST /projects/:id/assets/remove-missing — Remove eligible missing asset records
 *   POST /projects/:projectId/assets/auto-rename/preview — Preview Auto Rename
 *   POST /projects/:projectId/assets/auto-rename/apply — Apply a signed Auto Rename plan
 *
 * @param {object} deps
 * @param {string} deps.appName
 * @param {import('../services/project-service.js').ProjectService} deps.projectService
 * @param {ReturnType<import('../native/scan-client.js').createScanClient>} deps.scanClient
 *   The project scans of CreatorCrate Core.
 * @param {import('../services/workflow-query-service.js').WorkflowQueryService} deps.workflowQueryService
 * @param {import('../services/release-service.js').ReleaseService} deps.releaseService
 * @param {ReturnType<import('../services/native-category-management.js').createNativeCategoryManagement>} deps.projectAssetCategoryService
 * @param {ReturnType<import('../native/asset-action-client.js').createAssetActionClient>} deps.assetActionClient
 *   The asset actions of CreatorCrate Core.
 * @param {ReturnType<import('../services/asset-browser-preference-service.js').createAssetBrowserPreferenceService>} deps.assetBrowserPreferenceService
 *   Application-scoped preference service used only for bare Assets-page
 *   default resolution.
 * @param {ReturnType<import('../services/project-primary-image-service.js').createProjectPrimaryImageService>} deps.projectPrimaryImageService
 *   Application-scoped primary-image service used by the viewer and its
 *   mutation routes.
 * @param {import('../services/book-service.js').BookService} deps.bookService
 * @param {ReturnType<import('../services/book-primary-image-service.js').createBookPrimaryImageService>} deps.bookPrimaryImageService
 * @param {ReturnType<import('../native/auto-rename-client.js').createAutoRenameClient>} deps.autoRenameClient
 *   Auto Rename, as CreatorCrate Core reviews it and carries it out.
 * @param {object|null} [deps.applicationLogger]
 * @param {Function} [deps.previewProbe]
 *   Application-scoped bounded Krita preview probe used only by the viewer.
 */
export function createAssetsRouter({
  appName,
  projectService,
  scanClient,
  workflowQueryService,
  assetWorkflowMetadataService,
  releaseService,
  projectAssetCategoryService,
  assetActionClient,
  assetBrowserPreferenceService,
  autoRenameClient,
  projectPrimaryImageService,
  bookService,
  bookPrimaryImageService,
  applicationLogger = null,
  previewProbe,
  projectImageSettingsService,
} = {}) {
  if (!assetBrowserPreferenceService || typeof assetBrowserPreferenceService.resolveEffectiveCategory !== 'function') {
    throw new Error('createAssetsRouter requires an assetBrowserPreferenceService dependency.');
  }
  if (!projectAssetCategoryService || typeof projectAssetCategoryService.list !== 'function') {
    throw new Error('createAssetsRouter requires a projectAssetCategoryService dependency.');
  }
  if (!projectPrimaryImageService || typeof projectPrimaryImageService.getPrimaryImage !== 'function'
    || typeof projectPrimaryImageService.setPrimaryImage !== 'function'
    || typeof projectPrimaryImageService.clearPrimaryImage !== 'function') {
    throw new Error('createAssetsRouter requires a projectPrimaryImageService dependency.');
  }
  if (!bookService || typeof bookService.listBooks !== 'function') {
    throw new Error('createAssetsRouter requires a bookService dependency.');
  }
  if (!bookPrimaryImageService || typeof bookPrimaryImageService.setPrimaryImage !== 'function'
    || typeof bookPrimaryImageService.clearPrimaryImage !== 'function'
    || typeof bookPrimaryImageService.listBooksForAsset !== 'function') {
    throw new Error('createAssetsRouter requires a bookPrimaryImageService dependency.');
  }
  if (!autoRenameClient || typeof autoRenameClient.buildPlan !== 'function'
    || typeof autoRenameClient.applyPlan !== 'function') {
    throw new Error('createAssetsRouter requires an autoRenameClient dependency.');
  }
  if (typeof assetActionClient?.removeMissingAssets !== 'function') {
    throw new Error('createAssetsRouter requires an assetActionClient dependency.');
  }
  // What each reviewed plan's Apply actually did, kept for this process so an
  // Apply whose answer never reached the page can be settled by a read.
  const autoRenameAttempts = createAutoRenameAttempts();

  function logMissingAssetRemoval(projectId, result) {
    if (result.removedCount < 1) return;
    try {
      applicationLogger?.info?.({
        event: 'project.missing_assets.removed',
        kind: 'activity',
        subsystem: 'projects',
        message: 'Missing project assets removed.',
        projectId,
        context: {
          removedCount: result.removedCount,
          protectedCount: result.protectedCount,
          missingCandidateCount: result.totalMissingCandidates,
        },
      });
    } catch {
      // Activity logging must never alter completed missing-asset cleanup.
    }
  }

  const router = express.Router({ mergeParams: true });

  // GET /projects/:id/assets — Asset listing page
  router.get('/:id/assets', async (req, res, next) => {
    try {
      const query = req.query;
      const queryKeys = Object.keys(query);
      const hasReset = queryKeys.some((key) => key === 'resetFilters' || key.startsWith('resetFilters['));
      // Package B: Reset filters restores the effective saved/default View, so
      // the intent is validated on its own. A legacy scalar view is still
      // accepted on a Reset URL but never chooses the destination.
      if (hasReset) {
        if (query.resetFilters !== '1'
          || queryKeys.some((key) => key.startsWith('resetFilters[') || key.startsWith('view['))
          || (Object.hasOwn(query, 'view')
            && (typeof query.view !== 'string' || !['grid', 'list'].includes(query.view)))) {
          const error = new Error('Invalid asset filter reset request.');
          error.status = 400;
          throw error;
        }
        res.set('Cache-Control', 'no-store');
      }
      await renderProjectAssetsPage(req, res, {
        resetFilters: hasReset,
        appName,
        projectService,
        workflowQueryService,
        assetBrowserPreferenceService,
        projectAssetCategoryService,
        next,
      });
    } catch (err) {
      next(err);
    }
  });

  // POST /projects/:id/assets/remove-missing — Remove only eligible missing
  // asset records. CreatorCrate Core decides project mutability, what a
  // release, native work or processing recovery evidence protects, and the
  // removal, in one transaction.
  // The Project Assets confirmation submits this same form with
  // Accept: application/json and receives Core's own result instead of
  // a redirect. The scope is always the whole project, whatever the page shows.
  router.post('/:id/assets/remove-missing', asyncRoute(async (req, res, next) => {
    try {
      const enhanced = isEnhancedAssetRequest(req);
      const pageDefaultsService = enhanced ? null : getPageDefaultsService(req);
      const id = parseId(req.params.id);
      if (id === null || !await projectService.find(id)) {
        return enhanced ? sendRemoveMissingAssetsJsonFailure(res, { code: 'PROJECT_NOT_FOUND' }) : next(createNotFound());
      }

      let result;
      try {
        result = await assetActionClient.removeMissingAssets(id);
      } catch (err) {
        if (enhanced) return sendRemoveMissingAssetsJsonFailure(res, err);
        return handleRemoveMissingAssetsFailure(err, next);
      }
      logMissingAssetRemoval(id, result);

      if (enhanced) return res.json(buildRemoveMissingAssetsJson(id, result));

      return res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        id,
        readProjectAssetsReturnQuery(req, id),
        {
          missing_cleanup: 'ok',
          missing_removed: result.removedCount,
          missing_protected: result.protectedCount,
          missing_candidates: result.totalMissingCandidates,
        },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  function sendProjectAssetsDefaultsRequestError(req, res, next, id, errors) {
    if (isEnhancedAssetRequest(req)) {
      res.status(422).json({ status: 'error', errors });
      return;
    }
    retainAdmittedWork(req, renderProjectAssetsPage(req, res, {
      appName,
      projectService,
      workflowQueryService,
      assetBrowserPreferenceService,
      projectAssetCategoryService,
      status: 422,
      projectAssetsDefaultsDialogOpen: true,
      projectAssetsDefaultsErrors: errors,
      rawQuery: readProjectAssetsReturnQuery(req, id),
      allowSavedDefaultsRedirect: false,
    }).catch(next));
  }

  // WP3 scope activation: persists only which saved scope is active. Every
  // submitted default field is ignored, so an activation never saves the
  // current controls, never creates project override rows, and never resets.
  // A non-enhanced request returns to its unchanged filtering context.
  async function activateProjectAssetsDefaultsScope(req, res, next, id) {
    const enhanced = isEnhancedAssetRequest(req);
    const scope = req.body?.scope;
    if (scope !== 'global' && scope !== 'project') {
      sendProjectAssetsDefaultsRequestError(req, res, next, id, {
        scope: 'Choose either Global or Project-only defaults to activate.',
      });
      return;
    }

    const pageDefaultsService = getPageDefaultsService(req);
    const context = { projectId: id };
    let activation;
    try {
      activation = await pageDefaultsService.activatePageDefaultScope(ASSET_PAGE_DEFAULTS_PAGE, scope, context);
    } catch (err) {
      if (enhanced) {
        res.status(500).json({
          status: 'error',
          message: describeChangeFailure(err, 'Project Assets defaults scope could not be changed. No changes were made.').message,
        });
        return;
      }
      next(err);
      return;
    }

    if (!enhanced) {
      res.redirect(readProjectAssetsReturnUrl(req, id));
      return;
    }

    try {
      const optionCatalogues = await buildProjectAssetsDefaultOptionCatalogues(workflowQueryService);
      res.json({
        status: 'success',
        message: PROJECT_ASSETS_NOTICES.defaultsScopeActivated,
        activation,
        savedDefaults: pageDefaultsService.describeSavedDefaults(
          ASSET_PAGE_DEFAULTS_PAGE, optionCatalogues, context,
        ),
        defaults: resolveProjectAssetsScopedDefaults(pageDefaultsService, optionCatalogues, context),
      });
    } catch {
      // The scope change committed; only the follow-up read failed. Report
      // the acknowledged scope rather than claiming nothing changed.
      res.status(500).json({
        status: 'error',
        message: 'Project Assets defaults scope was changed, but the updated defaults could not be read. Reload the page.',
        activation,
      });
    }
  }

  router.post('/:id/assets/defaults', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null || !await projectService.find(id)) return next(createNotFound());

    // WP3: the request names its operation. No intent (the existing autosave
    // form) or 'save' is the full defaults save; 'activate-scope' only
    // switches the active scope; anything else is refused before any write.
    const intent = req.body?.intent;
    if (intent === PROJECT_ASSETS_DEFAULTS_INTENTS.activateScope) {
      await activateProjectAssetsDefaultsScope(req, res, next, id);
      return;
    }
    if (intent !== undefined && intent !== PROJECT_ASSETS_DEFAULTS_INTENTS.save) {
      sendProjectAssetsDefaultsRequestError(req, res, next, id, {
        intent: 'Choose a supported Project Assets defaults operation.',
      });
      return;
    }

    const pageDefaultsService = getPageDefaultsService(req);

    await handlePageDefaultsPost(req, res, next, {
      pageDefaultsService,
      page: ASSET_PAGE_DEFAULTS_PAGE,
      successMessage: PROJECT_ASSETS_NOTICES.defaultsSaved,
      saveErrorMessage: 'Project Assets defaults could not be saved. No changes were made.',
      validateSubmission: validateProjectAssetsDefaultsScope,
      save: ({ submittedValues, submission }) => pageDefaultsService.savePageDefaults(
        ASSET_PAGE_DEFAULTS_PAGE, submittedValues, { scope: submission.scope, projectId: id },
      ),
      onValidationError: ({ submittedValues, errors, submission }) => {
        retainAdmittedWork(req, renderProjectAssetsPage(req, res, {
          appName,
          projectService,
          workflowQueryService,
          assetBrowserPreferenceService,
          projectAssetCategoryService,
          status: 422,
          projectAssetsDefaultsDialogOpen: true,
          projectAssetsDefaultsSubmittedValues: submittedValues,
          projectAssetsDefaultsErrors: errors,
          projectAssetsDefaultsSelectedScope: submission?.scope || (req.body?.scope === 'project' ? 'project' : 'global'),
          rawQuery: readProjectAssetsReturnQuery(req, id),
          allowSavedDefaultsRedirect: false,
        }).catch(next));
      },
      // Every option was saved for the scope now in use, so these are in effect.
      onSuccess: ({ savedValues }) => {
        res.redirect(buildProjectAssetsDefaultsSuccessUrl(req, id, savedValues));
      },
    });
  }));

  // WP1 Reset defaults: removes saved defaults for one scope. It never touches
  // the current filter controls or the return URL's query; the client decides
  // what to show from the authoritative saved state in the answer.
  router.post('/:id/assets/defaults/reset', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null || !await projectService.find(id)) return next(createNotFound());

    const enhanced = isEnhancedAssetRequest(req);
    const pageDefaultsService = getPageDefaultsService(req);
    const scope = req.body?.scope;
    const context = { projectId: id };

    if (scope !== 'global' && scope !== 'project') {
      const errors = { scope: 'Choose either Global or Project-only defaults to reset.' };
      if (enhanced) {
        res.status(422).json({ status: 'error', errors });
        return;
      }
      retainAdmittedWork(req, renderProjectAssetsPage(req, res, {
        appName,
        projectService,
        workflowQueryService,
        assetBrowserPreferenceService,
        projectAssetCategoryService,
        status: 422,
        projectAssetsDefaultsDialogOpen: true,
        projectAssetsDefaultsErrors: errors,
        rawQuery: readProjectAssetsReturnQuery(req, id),
        allowSavedDefaultsRedirect: false,
      }).catch(next));
      return;
    }

    let reset;
    try {
      reset = scope === 'project'
        ? await pageDefaultsService.resetProjectPageDefaults(ASSET_PAGE_DEFAULTS_PAGE, context)
        : (await pageDefaultsService.resetGlobalPageDefaults(ASSET_PAGE_DEFAULTS_PAGE)).reset;
    } catch (err) {
      if (enhanced) {
        res.status(500).json({
          status: 'error',
          message: describeChangeFailure(err, 'Project Assets defaults could not be reset. No changes were made.').message,
        });
        return;
      }
      next(err);
      return;
    }

    if (!enhanced) {
      res.redirect(readProjectAssetsReturnUrl(req, id));
      return;
    }

    try {
      const optionCatalogues = await buildProjectAssetsDefaultOptionCatalogues(workflowQueryService);
      res.json({
        status: 'success',
        message: PROJECT_ASSETS_NOTICES.defaultsReset,
        reset,
        savedDefaults: pageDefaultsService.describeSavedDefaults(
          ASSET_PAGE_DEFAULTS_PAGE, optionCatalogues, context,
        ),
        defaults: resolveProjectAssetsScopedDefaults(pageDefaultsService, optionCatalogues, context),
      });
    } catch {
      // The reset committed; only the follow-up read failed. Say so rather
      // than claiming nothing changed.
      res.status(500).json({
        status: 'error',
        message: 'Project Assets defaults were reset, but the updated defaults could not be read. Reload the page.',
        reset,
      });
    }
  }));

  router.post('/:id/assets/nsfw-filter', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null || !await projectService.find(id)) return next(createNotFound());

    const enhanced = isEnhancedAssetRequest(req);
    let enabled;
    try {
      enabled = parseEnabledField(req.body?.enabled, { fieldLabel: 'enabled' });
    } catch (err) {
      if (!(err instanceof AssetCategoryValidationError)) return next(err);
      if (enhanced) {
        res.status(422).json({
          status: 'error',
          errors: err.errors || {},
          message: 'NSFW filter setting is invalid.',
        });
        return;
      }
      return renderProjectAssetsPage(req, res, {
        appName,
        projectService,
        workflowQueryService,
        assetBrowserPreferenceService,
        projectAssetCategoryService,
        status: 422,
        projectAssetsNsfwError: 'NSFW filter setting is invalid.',
        rawQuery: readProjectAssetsReturnQuery(req, id),
        allowSavedDefaultsRedirect: false,
      }).catch(next);
    }

    try {
      await getNsfwFilterSettingsService(req).setEnabled(enabled);
    } catch (err) {
      if (enhanced) {
        res.status(500).json({
          status: 'error',
          message: describeChangeFailure(err, 'NSFW filter could not be updated. The previous setting was kept.').message,
        });
        return;
      }
      return next(err);
    }

    if (enhanced) {
      res.json({
        status: 'success',
        enabled,
        message: `NSFW filter ${enabled ? 'enabled' : 'disabled'}.`,
      });
      return;
    }

    res.redirect(readProjectAssetsNsfwReturnUrl(req, id));
  }));

  // POST /projects/:projectId/assets/auto-rename/preview — Build a signed,
  // read-only plan for one complete concrete category. The order is supplied
  // as one strict JSON array and Core remains authoritative for membership and
  // category state.
  router.post('/:projectId/assets/auto-rename/preview', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const projectId = parseId(req.params.projectId);
      if (projectId === null) return refuseMissingAutoRenameProject(req, res, next);

      const project = await projectService.find(projectId);
      if (!project) return refuseMissingAutoRenameProject(req, res, next);

      const body = req.body || {};
      const categoryId = parseCanonicalPositiveId(body.categoryId);
      if (categoryId === null) {
        return renderAutoRenameBrowserError({
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          code: AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED,
          status: AUTO_RENAME_ERROR_STATUS[AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED],
          message: AUTO_RENAME_PREVIEW_MESSAGES[AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED],
          returnContext: buildAutoRenameReturnContext(body),
        });
      }

      const parsedOrder = parseStrictAutoRenameOrder(body.orderedAssetIds);
      if (!parsedOrder.valid) {
        return renderAutoRenameBrowserError({
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          code: AUTO_RENAME_ERROR_CODES.ORDER_INVALID,
          status: AUTO_RENAME_ERROR_STATUS[AUTO_RENAME_ERROR_CODES.ORDER_INVALID],
          message: AUTO_RENAME_PREVIEW_MESSAGES[AUTO_RENAME_ERROR_CODES.ORDER_INVALID],
          returnContext: buildAutoRenameReturnContext({
            ...body,
            categoryId: String(categoryId),
          }),
        });
      }

      const parsedSelection = parseStrictAutoRenameSelection(body.selectedAssetIds);
      if (!parsedSelection.valid || parsedSelection.ids.some((assetId) => !parsedOrder.ids.includes(assetId))) {
        return renderAutoRenameBrowserError({
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          code: AUTO_RENAME_ERROR_CODES.ORDER_INVALID,
          status: AUTO_RENAME_ERROR_STATUS[AUTO_RENAME_ERROR_CODES.ORDER_INVALID],
          message: AUTO_RENAME_PREVIEW_MESSAGES[AUTO_RENAME_ERROR_CODES.ORDER_INVALID],
          returnContext: buildAutoRenameReturnContext({
            ...body,
            categoryId: String(categoryId),
          }),
        });
      }

      try {
        const planInput = {
          projectId,
          categoryId,
          orderedAssetIds: parsedOrder.ids,
        };
        if (parsedSelection.ids.length > 0) planInput.selectedAssetIds = parsedSelection.ids;
        const plan = await autoRenameClient.buildPlan(planInput);
        const context = buildAutoRenameReturnContext({
          ...body,
          categoryId: String(categoryId),
        });
        const planModel = {
          ...buildAutoRenamePlanRenderModel(plan,
            projectImageSettingsService && (projectImageSettingsService.getPresentationPolicy?.()
              ?? projectImagePresentationPolicy(projectImageSettingsService.getPolicy()))),
          // Every review is its own Apply attempt, even when an identical plan
          // signs to the same token.
          attemptId: autoRenameAttempts.issue(projectId, plan.token),
        };
        if (isEnhancedAssetRequest(req)) {
          // The invoking page mounts the same confirmation; the token in it
          // stays the only Apply authority.
          return res.render('projects/auto-rename-confirmation-fragment.njk', {
            project,
            autoRenameConfirmationPlan: planModel,
            autoRenameConfirmationContext: context,
          }, (err, dialogHtml) => {
            if (err) return next(err);
            return res.json({ ...buildAutoRenamePreviewJson(projectId, planModel), dialogHtml });
          });
        }
        const cancelUrl = await buildAssetsRedirectUrl(
          workflowQueryService,
          projectId,
          context,
          {},
          pageDefaultsService,
        );
        return renderProjectAssetsPage(req, res, {
          appName,
          projectService,
          workflowQueryService,
          assetBrowserPreferenceService,
          projectAssetCategoryService,
          projectId,
          rawQuery: context,
          allowSavedDefaultsRedirect: false,
          autoRenameConfirmationDialogOpen: true,
          autoRenameConfirmationPlan: planModel,
          autoRenameConfirmationContext: context,
          autoRenameConfirmationReturnUrl: cancelUrl,
          next,
        }).catch(next);
      } catch (err) {
        return handleAutoRenameFailure(err, {
          operation: 'preview',
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          returnContext: buildAutoRenameReturnContext({
            ...body,
            categoryId: String(categoryId),
          }),
        });
      }
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/auto-rename/apply — Apply only the
  // plan that Core surveys again for the opaque signed token. The route
  // deliberately extracts no destination path or proposed filename from the
  // request.
  router.post('/:projectId/assets/auto-rename/apply', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const projectId = parseId(req.params.projectId);
      if (projectId === null) return refuseMissingAutoRenameProject(req, res, next);

      const project = await projectService.find(projectId);
      if (!project) return refuseMissingAutoRenameProject(req, res, next);

      const body = req.body || {};
      const token = typeof body.planToken === 'string'
        ? body.planToken
        : null;

      // The reviewed attempt this POST claims. Every Apply, async or native,
      // must name the attempt its Preview issued; without one nothing runs.
      const claimed = autoRenameAttempts.claim(projectId, body.attemptId, token);
      if (claimed.refusal) {
        return renderAutoRenameBrowserError({
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          ...claimed.refusal,
          returnContext: buildAutoRenameReturnContext(body),
        });
      }
      const attempt = claimed.attempt;

      let result;
      try {
        result = await autoRenameClient.applyPlan(projectId, token);
      } catch (err) {
        attempt.complete({
          outcome: autoRenameApplyOutcome(err),
          message: autoRenameUndone(err)?.message ?? AUTO_RENAME_APPLY_MESSAGES[err?.code] ?? 'Auto Rename could not be applied.',
        });
        return handleAutoRenameFailure(err, {
          operation: 'apply',
          appName,
          project,
          projectId,
          req,
          res,
          next,
          workflowQueryService,
          pageDefaultsService,
          returnContext: buildAutoRenameReturnContext(body),
        });
      }

      const applied = buildAutoRenameApplyJson(projectId, result);
      attempt.complete({
        outcome: 'committed',
        message: applied.message,
        renamed: applied.renamed,
        unchanged: applied.unchanged,
      });
      if (isEnhancedAssetRequest(req)) return res.json({ ...applied, attemptId: attempt.id });

      return res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        projectId,
        buildAutoRenameReturnContext(body),
        {
          notice: 'auto-rename-success',
          auto_rename_renamed: result.renamed,
          auto_rename_unchanged: result.unchanged,
        },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  // GET /projects/:projectId/assets/auto-rename/state — Read-only current
  // membership and paths of one concrete category, JSON only. An Apply whose
  // outcome is unknown is reconciled from this, so nothing is ever re-sent.
  // The paths are database observations only; with ?attempt= the answer also
  // says what that one reviewed Apply attempt did, if this process ran it.
  router.get('/:projectId/assets/auto-rename/state', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const project = projectId === null ? null : await projectService.find(projectId);
      if (!project) return sendAutoRenameJsonError(res, 404, AUTO_RENAME_ERROR_CODES.PROJECT_NOT_FOUND, 'Project not found.');

      const categoryId = parseCanonicalPositiveId(req.query.categoryId);
      if (categoryId === null) {
        return sendAutoRenameJsonError(res, 422, AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED,
          AUTO_RENAME_PREVIEW_MESSAGES[AUTO_RENAME_ERROR_CODES.CATEGORY_REQUIRED]);
      }
      const attemptId = req.query.attempt;
      if (attemptId !== undefined && !(typeof attemptId === 'string' && AUTO_RENAME_ATTEMPT_PATTERN.test(attemptId))) {
        return sendAutoRenameJsonError(res, 422, 'AUTO_RENAME_ATTEMPT_INVALID', 'The Auto Rename attempt is invalid.');
      }
      const category = await workflowQueryService.getProjectAutoRenameCategory(projectId, { category: String(categoryId) });
      if (category?.effectiveCategory?.id !== categoryId) {
        return sendAutoRenameJsonError(res, 422, AUTO_RENAME_ERROR_CODES.CATEGORY_INVALID,
          AUTO_RENAME_PREVIEW_MESSAGES[AUTO_RENAME_ERROR_CODES.CATEGORY_INVALID]);
      }
      return res.json({
        status: 'success',
        projectId,
        categoryId,
        ...(attemptId === undefined ? {} : { operation: autoRenameAttempts.read(projectId, attemptId) }),
        archived: isProjectArchived(project),
        assets: (category.assets || []).map((asset) => ({
          assetId: asset.id,
          relativePath: safeDisplayRelativePath(asset.relative_path),
        })),
      });
    } catch (err) {
      next(err);
    }
  }));

  // GET /projects/:projectId/assets/:assetId — Minimal asset viewer page
  router.get('/:projectId/assets/:assetId', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      if (projectId === null || assetId === null) {
        return next(createNotFound());
      }

      const data = await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.query);
      if (!data) {
        return next(createNotFound());
      }

      const assetTagEditor = await getAssetTagEditorData(req, data.asset);

      let primaryImage;
      try {
        primaryImage = await projectPrimaryImageService.getPrimaryImage(projectId);
      } catch (err) {
        return await handlePrimaryImageFailure(err, { next });
      }

      const viewerEligibility = await probePrimaryImageViewerEligibility(data, previewProbe);

      const notice = ASSET_ACTION_NOTICE_CODES.has(req.query.notice) ? req.query.notice : null;

      res.render('projects/asset-viewer.njk', {
        appName,
        ...await buildAssetViewerRenderModel(
          data,
          buildPrimaryImageViewerState(data, primaryImage, viewerEligibility),
          req,
          workflowQueryService,
          assetWorkflowMetadataService,
        ),
        ...assetTagEditor,
        notice,
        noticeMessage: notice ? ASSET_ACTION_NOTICE_MESSAGES[notice] : null,
      });
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/delete — Permanently delete
  // the viewed asset from disk and the index: a deletion of one asset.
  router.post('/:projectId/assets/:assetId/delete', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      // WP10A3-B: the Edit Asset dialog submits this same form with
      // Accept: application/json; the same deletion runs once.
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? await sendAssetFileIdentityRefusal(res, projectService, projectId) : next(createNotFound());
      }

      // The form carries the reviewed-state token the page rendered for the
      // asset it showed. It is required here (no token, a malformed one or a
      // repeated field is refused before Core is asked) and Core compares it
      // with the current row, so a Delete confirmed against an earlier state
      // of the asset never removes a later one. The token only ever confirms;
      // it never locates a file.
      const reviewToken = req.body?.[ASSET_DELETE_REVIEW_FIELD];
      let result;
      try {
        if (!isAssetDeleteReviewToken(reviewToken)) {
          throw Object.assign(new Error('The Delete request carries no valid reviewed asset state.'), {
            code: 'DELETE_REVIEW_INVALID',
          });
        }
        result = await assetActionClient.deleteAssets(projectId, [assetId], {
          reviewed: new Map([[assetId, reviewToken]]),
        });
      } catch (err) {
        if (enhanced) {
          // Read as soon as Core has told. Another request may have deleted
          // the row since; the answer describes the row, and both answers ask
          // for the project folder to be inspected.
          const record = await readAssetRecordPresence(workflowQueryService, projectId, assetId);
          return await sendAssetDeleteJsonFailure(res, err, {
            projectId,
            assetId,
            record,
            // Unread, it is not said to be gone: what became of the file is
            // told either way.
            projectExists: await projectService.find(projectId).then(Boolean, () => true),
            assetsUrl: async () => await buildAssetsRedirectUrl(workflowQueryService, projectId, req.body, {}, pageDefaultsService),
          });
        }
        return handleAssetActionFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, action: 'delete', previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(await buildAssetDeleteJson(projectId, assetId, result, async () => await buildAssetsRedirectUrl(
          workflowQueryService,
          projectId,
          req.body,
          { assets_deleted: 1 },
          pageDefaultsService,
        )));
      }

      return res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        projectId,
        req.body,
        { assets_deleted: 1 },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/primary-image — Set the
  // displayed eligible asset as the project's retained primary image.
  router.post('/:projectId/assets/:assetId/primary-image', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? sendPrimaryImageIdentityRefusal(res, projectId) : next(createNotFound());
      }

      let stored;
      try {
        stored = await projectPrimaryImageService.setPrimaryImage(projectId, assetId);
      } catch (err) {
        if (enhanced) return sendProjectPrimaryImageJsonFailure(res, err);
        return handlePrimaryImageFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(buildProjectPrimaryImageJson('primary-image-set', projectId, assetId, stored?.asset_id ?? assetId));
      }
      res.redirect(await buildAssetViewerRedirectUrl(
        workflowQueryService,
        projectId,
        assetId,
        req.body,
        { notice: 'primary-image-set', edit: 1 },
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/primary-image/remove — Remove
  // only the selection that still points at the displayed asset.
  router.post('/:projectId/assets/:assetId/primary-image/remove', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? sendPrimaryImageIdentityRefusal(res, projectId) : next(createNotFound());
      }

      try {
        // The displayed asset is the expected selection: the service clears
        // only a selection that still points at it (STALE_CLEAR otherwise).
        await projectPrimaryImageService.clearPrimaryImage(projectId, assetId);
      } catch (err) {
        if (enhanced) return sendProjectPrimaryImageJsonFailure(res, err);
        return handlePrimaryImageFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, previewProbe,
        }).catch(next);
      }

      if (enhanced) return res.json(buildProjectPrimaryImageJson('primary-image-removed', projectId, assetId, null));
      res.redirect(await buildAssetViewerRedirectUrl(
        workflowQueryService,
        projectId,
        assetId,
        req.body,
        { notice: 'primary-image-removed', edit: 1 },
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/book-primary-image — Set the displayed
  // asset as a book primary image after confirming the viewer URL owns it.
  router.post('/:projectId/assets/:assetId/book-primary-image', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? sendPrimaryImageIdentityRefusal(res, projectId) : next(createNotFound());
      }
      if (!await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.body)) {
        return enhanced
          ? sendPrimaryImageIdentityRefusal(res, await projectService?.find?.(projectId) ? projectId : null)
          : next(createNotFound());
      }

      const bookId = parseId(req.body?.bookId);
      let stored;
      try {
        if (bookId === null) {
          const error = new Error('Invalid book primary image request.');
          error.code = BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID;
          throw error;
        }
        stored = await bookPrimaryImageService.setPrimaryImage(bookId, assetId);
      } catch (err) {
        if (enhanced) return sendBookPrimaryImageJsonFailure(res, err);
        return handleBookPrimaryImageFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(buildBookPrimaryImageJson('book-primary-image-set', projectId, assetId, bookId, stored?.asset_id ?? assetId));
      }
      return res.redirect(await buildAssetViewerRedirectUrl(
        workflowQueryService,
        projectId,
        assetId,
        req.body,
        { notice: 'book-primary-image-set', edit: 1 },
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/book-primary-image/remove — Remove
  // only a selection that still points at the displayed asset.
  router.post('/:projectId/assets/:assetId/book-primary-image/remove', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? sendPrimaryImageIdentityRefusal(res, projectId) : next(createNotFound());
      }
      if (!await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.body)) {
        return enhanced
          ? sendPrimaryImageIdentityRefusal(res, await projectService?.find?.(projectId) ? projectId : null)
          : next(createNotFound());
      }

      const bookId = parseId(req.body?.bookId);
      try {
        if (bookId === null) {
          const error = new Error('Invalid book primary image request.');
          error.code = BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID;
          throw error;
        }
        // The displayed asset is the expected selection: only a Book selection
        // that still points at it is cleared (STALE_CLEAR otherwise).
        await bookPrimaryImageService.clearPrimaryImage(bookId, assetId);
      } catch (err) {
        if (enhanced) return sendBookPrimaryImageJsonFailure(res, err);
        return handleBookPrimaryImageFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(buildBookPrimaryImageJson('book-primary-image-removed', projectId, assetId, bookId, null));
      }
      return res.redirect(await buildAssetViewerRedirectUrl(
        workflowQueryService,
        projectId,
        assetId,
        req.body,
        { notice: 'book-primary-image-removed', edit: 1 },
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/rename — Have CreatorCrate Core
  // rename a single asset's file in place. Browser-origin forms submit a
  // basename, which keeps the extension; viewer-origin forms retain the
  // complete-filename action contract.
  router.post('/:projectId/assets/:assetId/rename', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      // WP10A3-A: the Edit Asset dialog submits this same form with
      // Accept: application/json; the same checks and the same request to Core run.
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? await sendAssetFileIdentityRefusal(res, projectService, projectId) : next(createNotFound());
      }
      const project = await projectService.find(projectId);
      if (!project) {
        return enhanced ? await sendAssetFileIdentityRefusal(res, projectService, null) : next(createNotFound());
      }

      const filename = req.body.filename;
      const origin = parseRenameOrigin(req.body.origin);

      if (origin === null) {
        if (enhanced) return sendAssetFileJsonFailure(res, { code: 'INVALID_ORIGIN' }, 'rename');
        return handleAssetActionFailure({ code: 'INVALID_ORIGIN' }, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          pageDefaultsService,
          project, projectId, assetId, action: 'rename', origin: 'viewer',
          submittedFilename: typeof filename === 'string' ? filename : '',
          previewProbe,
        }).catch(next);
      }

      let renamed;
      try {
        // F2B: a viewer-origin Rename (the Asset detail form, or a direct
        // caller of the legacy contract) always names the asset state it was
        // made against; a missing, malformed or repeated field is refused
        // (422), and Core refuses a state the asset no longer has (409) —
        // before any file is touched. The token never locates a file.
        renamed = origin === 'assets'
          ? await assetActionClient.renameAssetBasename(projectId, assetId, filename)
          : await assetActionClient.renameAsset(projectId, assetId, filename, {
            reviewed: req.body?.[ASSET_REVIEW_FIELD],
          });
      } catch (err) {
        if (enhanced) return sendAssetFileJsonFailure(res, err, 'rename');
        return handleAssetActionFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          pageDefaultsService,
          project, projectId, assetId, action: 'rename', origin,
          submittedFilename: typeof filename === 'string' ? filename : '',
          previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(await buildAssetFileActionJson('asset-renamed', projectId, renamed, origin, workflowQueryService, req.body));
      }

      const redirectUrl = origin === 'assets'
        ? await buildAssetsRedirectUrl(
          workflowQueryService,
          projectId,
          req.body,
          { notice: 'asset-renamed' },
          pageDefaultsService,
        )
        : await buildAssetViewerRedirectUrl(
          workflowQueryService,
          projectId,
          renamed.id,
          req.body,
          { notice: 'asset-renamed', edit: 1 },
        );
      res.redirect(redirectUrl);
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:projectId/assets/:assetId/move — Have CreatorCrate Core
  // move a single asset into an enabled project category's root directory, or
  // to the project root (Uncategorized). `destinationCategory` accepts only
  // "uncategorized" or a canonical positive-integer category ID string;
  // anything else is rejected here (422) before Core is ever asked.
  router.post('/:projectId/assets/:assetId/move', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const assetId = parseId(req.params.assetId);
      const enhanced = isEnhancedAssetRequest(req);
      if (projectId === null || assetId === null) {
        return enhanced ? await sendAssetFileIdentityRefusal(res, projectService, projectId) : next(createNotFound());
      }

      const rawDestination = req.body.destinationCategory;
      const parsedDestination = parseDestinationCategoryField(rawDestination);
      const submittedDestinationCategory = typeof rawDestination === 'string' ? rawDestination : '';

      if (!parsedDestination.ok) {
        if (enhanced) return sendAssetFileJsonFailure(res, { code: 'DESTINATION_CATEGORY_MALFORMED' }, 'move');
        return handleAssetActionFailure({ code: 'DESTINATION_CATEGORY_MALFORMED' }, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, action: 'move',
          submittedDestinationCategory, previewProbe,
        }).catch(next);
      }

      let moved;
      try {
        // F2B: as for the viewer Rename, the reviewed asset state is required
        // and compared with the current row by Core.
        moved = await assetActionClient.moveAsset(projectId, assetId, parsedDestination.value, {
          reviewed: req.body?.[ASSET_REVIEW_FIELD],
        });
      } catch (err) {
        if (enhanced) return sendAssetFileJsonFailure(res, err, 'move');
        return handleAssetActionFailure(err, {
          appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
          projectId, assetId, action: 'move',
          submittedDestinationCategory, previewProbe,
        }).catch(next);
      }

      if (enhanced) {
        return res.json(await buildAssetFileActionJson('asset-moved', projectId, moved, 'viewer', workflowQueryService, req.body));
      }

      res.redirect(await buildAssetViewerRedirectUrl(
        workflowQueryService,
        projectId,
        moved.id,
        req.body,
        { notice: 'asset-moved', edit: 1 },
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:id/scan — The Processing dialog's post-Apply refresh.
  // POST /projects/:id/scan/manual — The asset browser's manual scan form.
  // Both have Core synchronize the asset index, beside whatever else the
  // project is doing, and leave every protected path as recorded. Neither
  // settles recovery: a scan does that only for the reconciliation native
  // recovery requested. Core logs the scan with what it reconciled.
  router.post(['/:id/scan', '/:id/scan/manual'], asyncRoute(handleProjectScan));

  async function handleProjectScan(req, res, next) {
    const wantsJson = isEnhancedAssetRequest(req);
    const id = parseId(req.params.id);
    if (id === null) {
      if (wantsJson) {
        return sendAssetJsonError(res, 400, 'INVALID_PROJECT_ID', 'Project ID must be a positive integer.');
      }
      return next(createNotFound());
    }

    // The redirect reads the catalogue, so it is built outside the scan's own
    // try: its failure reaches the error handler and is never told as a scan
    // that failed on the filesystem.
    const redirectWith = async (outcome) => res.redirect(await buildAssetsRedirectUrl(
      workflowQueryService,
      id,
      req.body,
      outcome,
      getPageDefaultsService(req),
    ));

    // Likewise the lookup, which precedes it.
    const project = await projectService.find(id);
    if (!project) {
      if (wantsJson) {
        return sendAssetJsonError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
      }
      return next(createNotFound());
    }

    // Reject scans for archived projects. Archived projects remain readable
    // but must not permit manual scans. This server-side guard prevents
    // bypassing the template-level gating.
    const archived = isProjectArchived(project);
    let result;
    try {
      if (!archived) {
        result = await scanClient.scan(id, { signal: requestSignal(res) });
      } else if (wantsJson) {
        return sendAssetJsonError(res, 409, 'PROJECT_ARCHIVED', 'This project is archived and read-only.');
      }
    } catch (err) {
      const failure = describeScanFailure(err);
      if (failure.retryAfter !== undefined) res.set('Retry-After', String(failure.retryAfter));
      if (wantsJson) return sendAssetJsonError(res, failure.status, failure.code, failure.message);
      if (failure.notice === undefined) return next(Object.assign(new Error(failure.message), { status: failure.status }));
      return redirectWith({ scan_error: failure.notice });
    }

    if (archived) return redirectWith({ scan_error: 'archived' });

    if (wantsJson) {
      return res.json({
        ok: true,
        scan: {
          added: result.added,
          updated: result.updated,
          missing: result.removed,
          total: result.total,
        },
      });
    }

    // The scan's field is `removed`; the user-facing label is `Missing` —
    // CreatorCrate never deletes files merely because a scan no longer
    // finds them, so the redirect/template vocabulary avoids "removed".
    return redirectWith({
      scan_result: 'ok',
      added: result.added,
      updated: result.updated,
      missing: result.removed,
      total: result.total,
    });
  }

  // POST /projects/:id/assets/add-to-release — Bulk-add selected present
  // assets (from the current page-local selection) to one mutable release.
  // Delegates all validation and mutation to releaseService.addAssetsToRelease
  // — this route never reimplements mutability rules.
  router.post('/:id/assets/add-to-release', asyncRoute(async (req, res, next) => {
    let result;
    let project = null;
    try {
      const id = parseId(req.params.id);
      if (id === null) {
        return next(createNotFound());
      }

      project = await projectService.find(id);
      if (!project) {
        return next(createNotFound());
      }

      const normalizedSelection = normalizeSelectedAssetIds(req.body.selectedAssetIds);
      const submittedReleaseId = typeof req.body.releaseId === 'string' ? req.body.releaseId : '';

      if (!normalizedSelection.valid) {
        throw new ReleaseValidationError({ assetIds: 'Invalid asset selection format.' });
      }

      result = await releaseService.addAssetsToRelease(submittedReleaseId, id, normalizedSelection.ids);
    } catch (err) {
      // Without the project it was the lookup itself that failed.
      if (!project) return next(err);
      const { id } = project;

      // Any known release-service domain error (ReleaseNotFoundError,
      // ReleaseArchivedError, ReleaseParentArchivedError, ReleasePublishedError,
      // AssetNotFoundError) carries its own `.status` (404 or 422).
      // ReleaseValidationError does not set `.status` on itself — it always
      // maps to 422. Re-render the browser with the submitted selection and
      // release choice preserved, rather than replacing the whole page with a
      // bare error — this is a form submission, not a broken link.
      const status = err instanceof ReleaseValidationError
        ? 422
        : (typeof err.status === 'number' ? err.status : null);

      if (status !== null) {
        try {
          const pageDefaultsService = getPageDefaultsService(req);
          const presentation = resolveAssetBrowserPresentation(req.body, pageDefaultsService, { projectId: id });
          const data = await buildAssetBrowserPageData(workflowQueryService, id, project, presentation);
          if (!data) return next(createNotFound());
          const enrichedAssets = await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat);

          const normalizedSelection = normalizeSelectedAssetIds(req.body.selectedAssetIds);
          const submittedReleaseId = typeof req.body.releaseId === 'string' ? req.body.releaseId : '';

          return res.status(status).render('projects/assets.njk', {
            appName,
            ...await buildBrowserRenderModel(project, { ...data, assets: enrichedAssets }, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(req.body)),
            query: {},
            error: null,
            archivedError: null,
            bulkNotice: null,
            bulkError: { message: describeBulkError(err) },
            submittedSelectedAssetIds: normalizedSelection.valid ? normalizedSelection.ids : [],
            submittedReleaseId,
          });
        } catch (renderErr) {
          return next(renderErr);
        }
      }

      return next(err);
    }

    // The assets are added: what fails from here on never tells otherwise.
    const id = parseId(req.params.id);
    const added = { bulk_added: result.added, bulk_already: result.alreadyAssociated };
    let location = `/projects/${id}/assets?${new URLSearchParams(added)}`;
    try {
      location = await buildAssetsRedirectUrl(workflowQueryService, id, req.body, added, getPageDefaultsService(req));
    } catch {
      // Back to the project's assets, without the page's own filters.
    }
    return res.redirect(location);
  }));

  // POST /projects/:id/assets/create-release — Validate the selected present
  // assets, then preserve the POST body while handing presentation to the
  // canonical Releases host. Release creation and asset association remain
  // owned by POST /releases.
  router.post('/:id/assets/create-release', asyncRoute(async (req, res, next) => {
    const body = req.body || {};
    let project = null;

    try {
      const id = parseId(req.params.id);
      if (id === null) {
        return next(createNotFound());
      }

      project = await projectService.find(id);
      if (!project) {
        return next(createNotFound());
      }

      const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);
      if (!normalizedSelection.valid) {
        throw new ReleaseValidationError({ assetIds: 'Invalid asset selection format.' });
      }

      await releaseService.validateAndNormalizeSelectedAssetIds(
        id,
        normalizedSelection.ids,
      );

      return res.redirect(307, `/releases?new=assets&projectId=${id}`);
    } catch (err) {
      // Without the project it was the lookup itself that failed.
      if (!project) return next(err);
      const { id } = project;

      const status = err instanceof ReleaseValidationError
        ? 422
        : (typeof err.status === 'number' ? err.status : null);

      if (status !== null) {
        try {
          const pageDefaultsService = getPageDefaultsService(req);
          const presentation = resolveAssetBrowserPresentation(body, pageDefaultsService, { projectId: id });
          const data = await buildAssetBrowserPageData(workflowQueryService, id, project, presentation);
          if (!data) return next(createNotFound());
          const enrichedAssets = await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat);

          const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);
          return res.status(status).render('projects/assets.njk', {
            appName,
            ...await buildBrowserRenderModel(project, { ...data, assets: enrichedAssets }, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(body)),
            query: {},
            error: null,
            archivedError: null,
            bulkNotice: null,
            bulkError: { message: describeBulkError(err) },
            submittedSelectedAssetIds: normalizedSelection.valid ? normalizedSelection.ids : [],
            submittedReleaseId: null,
          });
        } catch (renderErr) {
          return next(renderErr);
        }
      }

      return next(err);
    }
  }));

  // POST /projects/:id/assets/move-selected — Batch-move selected present
  // assets to one category or Uncategorized. CreatorCrate Core decides
  // everything about it (asset presence, destination validity, conflicts). The
  // route only extracts and type-checks form fields.
  router.post('/:id/assets/move-selected', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const id = parseId(req.params.id);
      if (id === null) return next(createNotFound());

      const project = await projectService.find(id);
      if (!project) return next(createNotFound());

      const normalizedSelection = normalizeSelectedAssetIds(req.body.selectedAssetIds);
      const rawDestination = req.body.destinationCategory;
      const parsedDestination = parseDestinationCategoryField(rawDestination);

      const renderMoveError = async (status, message, selectedIds = []) => {
        try {
          const presentation = resolveAssetBrowserPresentation(req.body, pageDefaultsService, { projectId: id });
          const data = await buildAssetBrowserPageData(workflowQueryService, id, project, presentation);
          if (!data) return next(createNotFound());
          const enrichedAssets = await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat);
          return res.status(status).render('projects/assets.njk', {
            appName,
            ...await buildBrowserRenderModel(project, { ...data, assets: enrichedAssets }, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(req.body)),
            query: {},
            error: null,
            archivedError: null,
            bulkNotice: null,
            moveNotice: null,
            copyNotice: null,
            bulkMoveError: { message },
            copyError: null,
            submittedSelectedAssetIds: selectedIds,
            submittedDestinationCategory: typeof rawDestination === 'string' ? rawDestination : '',
          });
        } catch (renderErr) {
          return next(renderErr);
        }
      };

      if (!normalizedSelection.valid) {
        return renderMoveError(422, 'Invalid asset selection.');
      }

      if (normalizedSelection.ids.length === 0) {
        return renderMoveError(422, 'Select at least one asset to move.');
      }

      if (!parsedDestination.ok) {
        return renderMoveError(422, 'Choose a valid destination.', normalizedSelection.ids);
      }

      // Convert string IDs to positive integers; parseId rejects non-canonical strings.
      const assetIds = [];
      for (const idStr of normalizedSelection.ids) {
        const assetId = parseId(idStr);
        if (assetId === null) {
          return renderMoveError(422, 'Invalid asset selection.');
        }
        assetIds.push(assetId);
      }

      let result;
      try {
        result = await assetActionClient.moveAssets(id, assetIds, parsedDestination.value);
      } catch (err) {
        if (refusesAuthority(err)) return next(notAuthorized());
        const code = err && err.code;
        const status = BATCH_ASSET_ACTION_ERROR_STATUS[code];
        if (status === undefined) return next(err);
        if (status === 404) return next(createNotFound());
        return renderMoveError(status, describeBatchMoveError(err), normalizedSelection.ids);
      }

      res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        id,
        req.body,
        { assets_moved: result.movedCount },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:id/assets/copy-selected — Batch-copy selected present
  // assets to one category or Uncategorized. The route mirrors Move's strict
  // form parsing and browser-context handling; Core owns all project,
  // filesystem and indexed-row validation.
  router.post('/:id/assets/copy-selected', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const id = parseId(req.params.id);
      if (id === null) return next(createNotFound());

      const project = await projectService.find(id);
      if (!project) return next(createNotFound());

      const normalizedSelection = normalizeSelectedAssetIds(req.body.selectedAssetIds);
      const rawDestination = req.body.destinationCategory;
      const parsedDestination = parseDestinationCategoryField(rawDestination);
      const submittedDestinationCategory = typeof rawDestination === 'string' ? rawDestination : '';

      const renderCopyError = async (status, message, selectedIds = []) => {
        try {
          const presentation = resolveAssetBrowserPresentation(req.body, pageDefaultsService, { projectId: id });
          const data = await buildAssetBrowserPageData(workflowQueryService, id, project, presentation);
          if (!data) return next(createNotFound());
          const enrichedAssets = await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat);
          return res.status(status).render('projects/assets.njk', {
            appName,
            ...await buildBrowserRenderModel(project, { ...data, assets: enrichedAssets }, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(req.body)),
            query: {},
            error: null,
            archivedError: null,
            bulkNotice: null,
            moveNotice: null,
            copyNotice: null,
            bulkMoveError: null,
            copyError: { message },
            submittedSelectedAssetIds: selectedIds,
            submittedDestinationCategory,
          });
        } catch (renderErr) {
          return next(renderErr);
        }
      };

      if (!normalizedSelection.valid) {
        return renderCopyError(422, 'Invalid asset selection.');
      }

      if (normalizedSelection.ids.length === 0) {
        return renderCopyError(422, 'Select at least one asset to copy.');
      }

      if (!parsedDestination.ok) {
        return renderCopyError(422, 'Choose a valid destination category.', normalizedSelection.ids);
      }

      const assetIds = [];
      for (const idStr of normalizedSelection.ids) {
        const assetId = parseId(idStr);
        if (assetId === null) {
          return renderCopyError(422, 'Invalid asset selection.');
        }
        assetIds.push(assetId);
      }

      let result;
      try {
        result = await assetActionClient.copyAssets(id, assetIds, parsedDestination.value);
      } catch (err) {
        if (refusesAuthority(err)) return next(notAuthorized());
        const code = err && err.code;
        const status = COPY_ASSET_ACTION_ERROR_STATUS[code];
        if (status === undefined) return next(err);
        if (status === 404) return next(createNotFound());
        return renderCopyError(status, describeBatchCopyError(err), normalizedSelection.ids);
      }

      return res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        id,
        req.body,
        { assets_copied: result.copiedCount },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  // POST /projects/:id/assets/delete-selected — Permanently delete selected
  // present assets from disk and the index. Core owns all validation, staging,
  // rollback, cascade, and published-release policy.
  router.post('/:id/assets/delete-selected', asyncRoute(async (req, res, next) => {
    try {
      const pageDefaultsService = getPageDefaultsService(req);
      const id = parseId(req.params.id);
      if (id === null) return next(createNotFound());

      const project = await projectService.find(id);
      if (!project) return next(createNotFound());

      const body = req.body || {};
      const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);
      const submittedReleaseId = typeof body.releaseId === 'string' ? body.releaseId : '';
      const submittedDestinationCategory = typeof body.destinationCategory === 'string'
        ? body.destinationCategory
        : '';

      const renderDeleteError = async (status, message, selectedIds = []) => {
        try {
          const presentation = resolveAssetBrowserPresentation(body, pageDefaultsService, { projectId: id });
          const data = await buildAssetBrowserPageData(workflowQueryService, id, project, presentation);
          if (!data) return next(createNotFound());
          const enrichedAssets = await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat);
          return res.status(status).render('projects/assets.njk', {
            appName,
            ...await buildBrowserRenderModel(project, { ...data, assets: enrichedAssets }, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(body)),
            query: {},
            error: null,
            archivedError: null,
            bulkNotice: null,
            moveNotice: null,
            copyNotice: null,
            deleteNotice: null,
            bulkMoveError: null,
            copyError: null,
            deleteError: { message },
            submittedSelectedAssetIds: selectedIds,
            submittedReleaseId,
            submittedDestinationCategory,
          });
        } catch (renderErr) {
          return next(renderErr);
        }
      };

      if (!normalizedSelection.valid) {
        return renderDeleteError(422, 'Invalid asset selection.');
      }

      if (normalizedSelection.ids.length === 0) {
        return renderDeleteError(422, 'Select at least one asset to delete.');
      }

      const assetIds = [];
      for (const idStr of normalizedSelection.ids) {
        const assetId = parseId(idStr);
        if (assetId === null) {
          return renderDeleteError(422, 'Invalid asset selection.', normalizedSelection.ids);
        }
        assetIds.push(assetId);
      }

      let result;
      try {
        result = await assetActionClient.deleteAssets(id, assetIds);
      } catch (err) {
        if (refusesAuthority(err)) return next(notAuthorized());
        const code = err && err.code;
        const status = DELETE_ASSET_ACTION_ERROR_STATUS[code];
        if (status === undefined) return next(err);
        if (status === 404) return next(createNotFound());
        return renderDeleteError(status, describeBatchDeleteError(err), normalizedSelection.ids);
      }

      return res.redirect(await buildAssetsRedirectUrl(
        workflowQueryService,
        id,
        body,
        { assets_deleted: result.deletedCount },
        pageDefaultsService,
      ));
    } catch (err) {
      next(err);
    }
  }));

  return router;
}







function handleRemoveMissingAssetsFailure(err, next) {
  const code = err && err.code;
  const status = code ? REMOVE_MISSING_ASSETS_ERROR_STATUS[code] : undefined;
  if (refusesAuthority(err)) return next(Object.assign(new Error(REMOVE_MISSING_NOT_AUTHORIZED), { status: 403 }));
  if (status === undefined) return next(err);
  if (status === 404) return next(createNotFound());

  const controlled = new Error(
    REMOVE_MISSING_ASSETS_ERROR_MESSAGES[code]
      || 'Missing asset records could not be removed. Please try again.'
  );
  controlled.status = status;
  return next(controlled);
}







// Every count and id comes from Core's result for this request; the outcome
// only names which of its cases occurred. The ids are null where they are too
// many to tell.
function buildRemoveMissingAssetsJson(projectId, result) {
  const removedCount = result.removedCount;
  const protectedCount = result.protectedCount;
  const candidates = result.totalMissingCandidates;
  const plural = (count) => (count === 1 ? '' : 's');
  let outcome;
  let message;
  if (candidates === 0) {
    outcome = 'none-missing';
    message = 'No asset records were marked missing, so nothing was removed.';
  } else if (removedCount === 0) {
    outcome = 'protected-only';
    message = `Nothing was removed: ${protectedCount} missing asset record${plural(protectedCount)} ${protectedCount === 1 ? 'is' : 'are'} protected by published-release rules and ${protectedCount === 1 ? 'was' : 'were'} kept.`;
  } else {
    outcome = 'removed';
    message = `Removed ${removedCount} of ${candidates} missing asset record${plural(candidates)}. No files were deleted.`;
    if (protectedCount > 0) {
      message += ` Kept ${protectedCount} missing asset record${plural(protectedCount)} protected by published-release rules.`;
    }
  }
  return {
    status: 'success',
    outcome,
    projectId,
    removedCount,
    protectedCount,
    totalMissingCandidates: candidates,
    removedAssetIds: result.removedAssetIds,
    protectedAssetIds: result.protectedAssetIds,
    message,
    refresh: removedCount > 0,
  };
}

// outcome 'refused': nothing was changed, as the project or the request does
// not allow it, or as Core could not be asked.
// outcome 'failed': the removal transaction rolled back, so nothing was removed.
// outcome 'unknown': an unexpected error, which proves nothing either way; the
// client treats it as unconfirmed. No error detail is ever sent.
function sendRemoveMissingAssetsJsonFailure(res, err) {
  const code = err && err.code;
  const status = code ? REMOVE_MISSING_ASSETS_ERROR_STATUS[code] : undefined;
  if (refusesAuthority(err)) {
    return res.status(403).json({
      status: 'error',
      outcome: 'refused',
      code: 'REMOVE_MISSING_NOT_AUTHORIZED',
      message: `${REMOVE_MISSING_NOT_AUTHORIZED} Nothing was removed.`,
    });
  }
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return res.status(err.status).json({
      status: 'error',
      outcome: 'refused',
      code: 'REMOVE_MISSING_UNAVAILABLE',
      message: `${err.busy ? 'CreatorCrate is busy.' : 'Missing asset records cannot be removed right now.'} Nothing was removed. Try again in a moment.`,
    });
  }
  if (status === undefined) {
    return res.status(500).json({
      status: 'error',
      outcome: 'unknown',
      code: 'REMOVE_MISSING_UNCONFIRMED',
      message: 'Could not confirm whether missing asset records were removed.',
    });
  }
  const failed = code === 'REMOVE_MISSING_DATABASE_OPERATION_FAILED';
  const message = status === 404
    ? 'Project not found. Nothing was removed.'
    : failed
      ? 'Missing asset records could not be removed. The change was rolled back, so nothing was removed.'
      : `${REMOVE_MISSING_ASSETS_ERROR_MESSAGES[code]} Nothing was removed.`;
  return res.status(status).json({
    status: 'error',
    outcome: failed ? 'failed' : 'refused',
    code: status === 404 ? 'PROJECT_NOT_FOUND' : code,
    message,
  });
}

function sendAssetJsonError(res, status, code, message) {
  return res.status(status).json({ ok: false, error: { code, message } });
}

function buildProjectAssetsDefaultsSuccessUrl(req, projectId, values) {
  const url = new URL(readProjectAssetsReturnUrl(req, projectId), 'http://creatorcrate.local');
  for (const { key } of ASSET_PRESENTATION_OPTIONS) {
    const value = values?.[key];
    if (value !== undefined) url.searchParams.set(key, String(value));
  }
  const inheritedFilterDefaults = [];
  for (const key of ['tag', 'extension']) {
    url.searchParams.delete(key);
    const value = values?.[key];
    if (Array.isArray(value) && value.length > 0) {
      value.forEach((member) => url.searchParams.append(key, String(member)));
      inheritedFilterDefaults.push(key);
    } else if (value !== undefined && value !== 'all') {
      url.searchParams.set(key, String(value));
      inheritedFilterDefaults.push(key);
    }
  }
  url.searchParams.delete('inheritedFilterDefaults');
  if (inheritedFilterDefaults.length > 0) {
    url.searchParams.set('inheritedFilterDefaults', inheritedFilterDefaults.join(','));
  }
  url.searchParams.set('notice', 'project_assets_defaults_saved');
  return `${url.pathname}?${url.searchParams.toString()}`;
}

function readProjectAssetsNsfwReturnUrl(req, projectId) {
  return readProjectAssetsReturnUrl(req, projectId);
}





function getAssetTagService(req) {
  const service = req.app?.locals?.assetTagService;
  if (!service) {
    throw new Error('Asset Viewer requires app.locals.assetTagService.');
  }
  return service;
}

function getTagService(req) {
  const service = req.app?.locals?.tagService;
  if (!service) {
    throw new Error('Asset Viewer requires app.locals.tagService.');
  }
  return service;
}

async function getAssetTagEditorData(req, asset) {
  const [assigned, tags] = await Promise.all([
    getAssetTagService(req).listAssetTags(asset.id), getTagService(req).listTags(),
  ]);
  const assetTags = assigned.map((tag) => ({ id: tag.id, displayName: tag.display_name }));
  return {
    assetTags,
    assetTagOptions: tags.map((tag) => ({
      value: String(tag.id),
      label: tag.display_name,
    })),
    selectedAssetTagIds: assetTags.map((tag) => String(tag.id)),
    confirmedAssetTagIds: assetTags.map((tag) => String(tag.id)),
    // WP10A1-F3: the reviewed-state witness of the saved set read above (never
    // of a submitted selection), carried back by every tag save.
    assetTagReview: assetTagReviewToken({
      projectId: asset.project_id,
      assetId: asset.id,
      tagIds: assetTags.map((tag) => tag.id),
    }),
  };
}

async function getBookPrimaryImageEditorData(req, assetId) {
  const bookService = req?.app?.locals?.bookService;
  const bookPrimaryImageService = req?.app?.locals?.bookPrimaryImageService;
  if (!bookService || !bookPrimaryImageService) {
    return {
      bookPrimaryImageOptions: [],
      bookPrimaryImageUsages: [],
    };
  }

  return {
    bookPrimaryImageOptions: (await bookService.listBooks()).map((book) => ({
      id: book.id,
      value: String(book.id),
      label: book.title,
    })),
    bookPrimaryImageUsages: (await bookPrimaryImageService.listBooksForAsset(assetId)).map((book) => ({
      id: book.id,
      title: book.title,
    })),
  };
}

/**
 * Build the normal viewer model for a controlled tag failure submitted by its
 * Edit Asset dialog. Kept here so tag routing does not duplicate the viewer
 * model or depend on the assets router itself.
 */
export async function buildAssetViewerTagFailureRenderModel({
  req,
  data,
  workflowQueryService,
  assetWorkflowMetadataService,
  projectPrimaryImageService,
  submittedTagIds,
  errors,
  previewProbe,
} = {}) {
  const assetTagEditor = await getAssetTagEditorData(req, data.asset);
  const errorMessages = Object.values(errors || {});
  const viewerEligibility = await probePrimaryImageViewerEligibility(data, previewProbe);

  return buildAssetViewerRenderModel(data, {
    ...buildPrimaryImageViewerState(
      data,
      await projectPrimaryImageService.getPrimaryImage(data.project.id),
      viewerEligibility,
    ),
    ...assetTagEditor,
    assetEditDialogOpen: true,
    selectedAssetTagIds: submittedTagIds === undefined
      ? assetTagEditor.selectedAssetTagIds
      : submittedTagIds,
    formError: {
      message: [
        'Could not update the asset tags. No changes were made.',
        ...errorMessages,
      ].join(' '),
    },
  }, req, workflowQueryService, assetWorkflowMetadataService);
}













function parseRenameOrigin(raw) {
  // Omitted origin is retained as the legacy viewer-origin contract for
  // direct callers; an explicit origin must be one of the fixed values.
  if (raw === undefined) return 'viewer';
  return ASSET_RENAME_ORIGINS.has(raw) ? raw : null;
}

/**
 * Build a pageUrl(overrides) closure for the asset browser. Deliberately
 * independent of `req.path` — it is reused both by the GET browser route
 * and by POST error re-renders (scan, bulk add-to-release), whose path is
 * not `/projects/:id/assets`, so the generated links must always point back
 * at the canonical browser path regardless of which route is rendering.
 */


/**
 * Render-model fields shared by the GET browser route and any POST route
 * that re-renders the same template (e.g. bulk-add or asset-action failure).
 * Centralizing this keeps both call sites in sync as the browser model grows.
 */




/**
 * Locally rebuild a normalized `/projects/:id/assets` URL from raw
 * category/search/filter/sort/page context (e.g. hidden hidden form fields
 * echoed back by a POST) plus a small set of extra result-notice query
 * params. Never accepts or forwards an arbitrary return URL supplied by the
 * client — the path is always the canonical browser path for `projectId`,
 * and the context passes through `getProjectAssetBrowserContext`'s
 * normalization (invalid category -> All, unknown fields dropped, etc.)
 * before being re-serialized.
 *
 * @param {import('../services/workflow-query-service.js').WorkflowQueryService} workflowQueryService
 * @param {number} projectId
 * @param {object} rawContext - raw category/search/extension/... fields
 * @param {object} [extraQuery] - additional flat string/number query params
 *   (e.g. scan_result, added, updated, missing, total, bulk_added, bulk_already)
 */






function parseStrictAutoRenameOrder(raw) {
  if (typeof raw !== 'string' || raw.length === 0) return { valid: false, ids: [] };

  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return { valid: false, ids: [] };
  }
  if (!Array.isArray(parsed) || parsed.length === 0) return { valid: false, ids: [] };

  const ids = [];
  const seen = new Set();
  for (const value of parsed) {
    if (!Number.isSafeInteger(value) || value <= 0 || seen.has(value)) {
      return { valid: false, ids: [] };
    }
    seen.add(value);
    ids.push(value);
  }
  return { valid: true, ids };
}

function parseStrictAutoRenameSelection(raw) {
  if (raw === undefined || raw === '') return { valid: true, ids: [] };
  if (typeof raw !== 'string') return { valid: false, ids: [] };

  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return { valid: false, ids: [] };
  }
  if (!Array.isArray(parsed)) return { valid: false, ids: [] };

  const ids = [];
  const seen = new Set();
  for (const value of parsed) {
    if (!Number.isSafeInteger(value) || value <= 0 || seen.has(value)) {
      return { valid: false, ids: [] };
    }
    seen.add(value);
    ids.push(value);
  }
  return { valid: true, ids };
}

// Auto Rename round-trips the same asset-browser fields as the other action
// forms. categoryId is the form's authoritative category, so a submitted
// `category` field is never read. Only string (or repeated string) values of
// allowlisted keys are kept; canonical normalization happens when the
// context is rendered or turned into a redirect URL.
function buildAutoRenameReturnContext(rawContext = {}) {
  const context = {};
  const categoryId = parseCanonicalPositiveId(rawContext.categoryId);
  if (categoryId !== null) context.category = String(categoryId);
  for (const key of ASSET_BROWSER_CONTEXT_FIELDS) {
    if (key === 'category' || !Object.hasOwn(rawContext, key)) continue;
    const value = readAutoRenameContextValue(rawContext[key]);
    if (value !== null) context[key] = value;
  }
  const inheritedFilterDefaults = getProjectAssetsInheritedFilterDefaults(rawContext);
  if (inheritedFilterDefaults.length > 0) {
    context.inheritedFilterDefaults = inheritedFilterDefaults.join(',');
  }
  return context;
}

function readAutoRenameContextValue(raw) {
  if (typeof raw === 'string') return raw === '' ? null : raw;
  if (!Array.isArray(raw)) return null;
  const values = raw.filter((value) => typeof value === 'string' && value !== '');
  return values.length > 0 ? values : null;
}

function safeDisplayRelativePath(value) {
  if (typeof value !== 'string' || value.length === 0) return '—';
  if (
    value.startsWith('/')
    || value.startsWith('\\')
    || /^[A-Za-z]:[\\/]/.test(value)
    || value.split(/[\\/]/).some((segment) => segment === '..')
    || /[\u0000-\u001f\u007f]/u.test(value)
  ) {
    return 'Unavailable';
  }
  return value;
}

function safeDisplayOptionalRelativePath(value) {
  if (value === null || value === undefined || value === '') return null;
  const display = safeDisplayRelativePath(value);
  return display === '—' ? null : display;
}

function safeDisplayFilename(value) {
  if (typeof value !== 'string' || value.length === 0) return '—';
  if (
    value.includes('/')
    || value.includes('\\')
    || value === '.'
    || value === '..'
    || /[\u0000-\u001f\u007f]/u.test(value)
  ) {
    return 'Unavailable';
  }
  return value;
}

function extensionFromFilename(filename) {
  if (typeof filename !== 'string') return '';
  const dot = filename.lastIndexOf('.');
  return dot > 0 && dot < filename.length - 1 ? filename.slice(dot + 1).toLowerCase() : '';
}

function buildAutoRenameItemPreviewModel(projectId, item, policyFingerprint) {
  const extension = typeof item.extension === 'string' && item.extension.length > 0
    ? item.extension.toLowerCase()
    : extensionFromFilename(item.currentFilename);
  const typeLabel = extension ? extension.toUpperCase() : 'File';
  const present = item.presenceState === 'present'
    || item.isPresent === true
    || item.is_present === 1
    || item.is_present === true;

  if (!present || item.reason === 'missing' || item.reason === 'unsupported-source') {
    return {
      thumbnailUrl: null,
      previewKind: null,
      previewState: 'missing',
      previewRevision: null,
      typeLabel,
    };
  }

  const classification = classifyPreviewable({
    extension,
    mime_type: item.mimeType ?? item.mime_type,
  });
  if (!classification.supported) {
    return {
      thumbnailUrl: null,
      previewKind: null,
      previewState: 'unsupported',
      previewRevision: null,
      typeLabel,
    };
  }

  const source = {
    project_id: projectId,
    id: item.assetId,
    relative_path: item.currentRelativePath,
    size_bytes: item.sizeBytes ?? item.size_bytes,
    modified_at: item.modifiedAt ?? item.modified_at,
    extension,
    source_animated: item.sourceAnimated ?? item.source_animated,
    source_generation: item.sourceGeneration ?? item.source_generation,
    is_present: 1,
  };
  const revision = buildAssetRevisionToken(source,
    policyFingerprint?.fingerprintFor?.(source) ?? policyFingerprint);
  const query = revision ? new URLSearchParams({ v: revision }).toString() : null;

  return {
    thumbnailUrl: query
      ? `/projects/${projectId}/assets/${item.assetId}/thumbnail?${query}`
      : null,
    previewKind: classification.kind,
    previewState: 'previewable',
    previewRevision: revision,
    typeLabel,
  };
}

function categoryGroupKey(item) {
  if (Number.isSafeInteger(item.categoryId) && item.categoryId > 0) {
    return `category:${item.categoryId}`;
  }
  return item.reason === 'uncategorized' ? 'uncategorized' : 'unavailable-category';
}

function categoryGroupLabel(item) {
  if (typeof item.categoryDisplayName === 'string' && item.categoryDisplayName.length > 0) {
    return item.categoryDisplayName;
  }
  if (item.reason === 'uncategorized') return 'Uncategorized';
  return 'Unavailable category';
}

export function buildAutoRenamePlanRenderModel(plan, policyFingerprint) {
  const sourceItems = Array.isArray(plan?.items) ? plan.items : [];
  const selectionMode = Array.isArray(plan?.selectedAssetIds)
    && plan.selectedAssetIds.length > 0
    ? 'selected'
    : 'category';
  const selectedAssetIdSet = selectionMode === 'selected'
    ? new Set(plan.selectedAssetIds)
    : null;
  const displaySourceItems = selectedAssetIdSet
    ? sourceItems.filter((item) => selectedAssetIdSet.has(item.assetId))
    : sourceItems;
  const sourceItemsById = new Map(sourceItems.map((item) => [item.assetId, item]));
  const items = displaySourceItems.map((item) => {
    const blockedReason = item.status === 'blocked'
      ? (AUTO_RENAME_BLOCK_REASON_MESSAGES[item.reason] || 'This asset cannot be renamed safely.')
      : null;
    const preview = buildAutoRenameItemPreviewModel(plan.projectId, item, policyFingerprint);
    return {
      assetId: item.assetId,
      categoryId: item.categoryId ?? null,
      categoryDisplayName: item.categoryDisplayName ?? null,
      categoryDirectorySlug: safeDisplayOptionalRelativePath(item.categoryDirectorySlug),
      currentRelativePath: safeDisplayRelativePath(item.currentRelativePath),
      proposedRelativePath: safeDisplayRelativePath(item.proposedRelativePath),
      currentFilename: safeDisplayFilename(item.currentFilename),
      proposedFilename: safeDisplayFilename(item.proposedFilename),
      status: item.status,
      statusLabel: item.status === 'rename'
        ? 'Rename'
        : item.status === 'unchanged'
          ? 'Unchanged'
          : 'Blocked',
      blockedReason,
      thumbnailUrl: preview.thumbnailUrl,
      previewKind: preview.previewKind,
      previewState: preview.previewState,
      previewRevision: preview.previewRevision,
      typeLabel: preview.typeLabel,
    };
  });

  const groupsByKey = new Map();
  for (const item of items) {
    const sourceItem = sourceItemsById.get(item.assetId) || {};
    const key = categoryGroupKey(sourceItem);
    if (!groupsByKey.has(key)) {
      groupsByKey.set(key, {
        categoryId: item.categoryId,
        categoryDisplayName: categoryGroupLabel(sourceItem),
        categoryDirectorySlug: item.categoryDirectorySlug,
        items: [],
      });
    }
    const group = groupsByKey.get(key);
    group.items.push({
      ...item,
      position: group.items.length + 1,
      groupSize: 0,
    });
  }

  const categoryGroups = [...groupsByKey.values()].map((group) => ({
    ...group,
    items: group.items.map((item) => ({ ...item, groupSize: group.items.length })),
  }));

  return {
    ...(plan || {}),
    selectionMode,
    orderedAssetIds: Array.isArray(plan?.orderedAssetIds)
      ? [...plan.orderedAssetIds]
      : items.map((item) => item.assetId),
    items,
    categoryGroups,
  };
}

function sendAutoRenameJsonError(res, status, code, message, outcome = null) {
  return res.status(status).json({
    status: 'error',
    code,
    message,
    ...(outcome ? { outcome, recoveryRequired: outcome === 'recovery-required' } : {}),
  });
}

function refuseMissingAutoRenameProject(req, res, next) {
  if (!isEnhancedAssetRequest(req)) return next(createNotFound());
  return sendAutoRenameJsonError(res, 404, AUTO_RENAME_ERROR_CODES.PROJECT_NOT_FOUND, 'Project not found.', 'refused');
}

// A request that Core did not accept or could not be asked: nothing was done.
function autoRenameUndone(err) {
  if (refusesAuthority(err)) return { status: 403, code: 'AUTO_RENAME_NOT_AUTHORIZED', message: AUTO_RENAME_NOT_AUTHORIZED };
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return { status: err.status, code: 'AUTO_RENAME_UNAVAILABLE', message: err.message };
  }
  return null;
}

// What an Apply refusal establishes about the project. Only Core's own
// restoration may be reported as nothing renamed; an error without a known
// code proves nothing either way.
function autoRenameApplyOutcome(err) {
  if (autoRenameUndone(err)) return 'refused';
  const code = err?.code;
  if (code === AUTO_RENAME_ERROR_CODES.AUTO_RENAME_RECOVERY_REQUIRED) return 'recovery-required';
  if (code === AUTO_RENAME_ERROR_CODES.AUTO_RENAME_FAILED) return 'restored';
  return Object.hasOwn(AUTO_RENAME_ERROR_STATUS, code) ? 'refused' : 'unknown';
}

const AUTO_RENAME_ATTEMPT_LIMIT = 500;
const AUTO_RENAME_ATTEMPT_PATTERN = /^[0-9a-f]{32}$/;
const AUTO_RENAME_ATTEMPT_MESSAGES = Object.freeze({
  required: 'This Auto Rename review cannot be identified. No files were renamed. Choose Auto Rename again to review the current files.',
  unknown: 'This Auto Rename review is no longer available. No files were renamed. Choose Auto Rename again to review the current files.',
  used: 'This Auto Rename review was already submitted, so it was not applied again. Check the project files before choosing Auto Rename again.',
});

function autoRenameTokenDigest(token) {
  return crypto.createHash('sha256').update(token).digest('hex');
}

// One record per reviewed Apply attempt: a random, server-issued id bound to
// its project and to the digest of the signed plan it reviewed. Identical
// plans sign to identical tokens, so the token never names an attempt.
//
// issued -> applying -> completed, each attempt at most once. Only a completed
// attempt carries a receipt. Bounded and in memory: a missing or evicted
// attempt is reported as unknown, never as another attempt's result, and its
// absence never proves an Apply did not, or will not, run.
function createAutoRenameAttempts() {
  const attempts = new Map();
  const keyOf = (projectId, id) => `${projectId}:${id}`;
  const refuse = (status, code, message, outcome = 'refused') => ({ refusal: { status, code, message, outcome } });
  return {
    issue(projectId, token) {
      const id = crypto.randomBytes(16).toString('hex');
      attempts.set(keyOf(projectId, id), {
        projectId, tokenDigest: autoRenameTokenDigest(token), state: 'issued', receipt: null,
      });
      while (attempts.size > AUTO_RENAME_ATTEMPT_LIMIT) attempts.delete(attempts.keys().next().value);
      return id;
    },
    // Moves an issued attempt to applying before Core is asked, so the
    // same attempt can never run twice. Any refusal here ran nothing.
    claim(projectId, rawId, token) {
      if (rawId === undefined || rawId === '') {
        return refuse(422, 'AUTO_RENAME_ATTEMPT_REQUIRED', AUTO_RENAME_ATTEMPT_MESSAGES.required);
      }
      if (typeof rawId !== 'string' || !AUTO_RENAME_ATTEMPT_PATTERN.test(rawId)) {
        return refuse(422, 'AUTO_RENAME_ATTEMPT_INVALID', AUTO_RENAME_ATTEMPT_MESSAGES.required);
      }
      const key = keyOf(projectId, rawId);
      const record = attempts.get(key);
      if (!record || record.projectId !== projectId || typeof token !== 'string' || token.length === 0
        || !crypto.timingSafeEqual(Buffer.from(record.tokenDigest), Buffer.from(autoRenameTokenDigest(token)))) {
        return refuse(409, 'AUTO_RENAME_ATTEMPT_UNKNOWN', AUTO_RENAME_ATTEMPT_MESSAGES.unknown);
      }
      // A repeated POST of this attempt runs nothing and records nothing; what
      // the attempt did is only in its own receipt.
      if (record.state !== 'issued') {
        return refuse(409, 'AUTO_RENAME_ATTEMPT_USED', AUTO_RENAME_ATTEMPT_MESSAGES.used, 'unknown');
      }
      record.state = 'applying';
      return {
        attempt: {
          id: rawId,
          complete(receipt) {
            record.state = 'completed';
            record.receipt = Object.freeze({ ...receipt });
            // Kept as recent evidence; a record already evicted stays unknown.
            if (attempts.get(key) === record) {
              attempts.delete(key);
              attempts.set(key, record);
            }
          },
        },
      };
    },
    // What the server knows about exactly this attempt of this project.
    read(projectId, id) {
      const record = attempts.get(keyOf(projectId, id));
      if (!record || record.projectId !== projectId) return { attemptId: id, state: 'unknown', recorded: false };
      if (record.state !== 'completed') return { attemptId: id, state: record.state, recorded: false };
      return { attemptId: id, state: 'completed', recorded: true, ...record.receipt };
    },
  };
}

// The reviewed operation, for the page that mounts the confirmation. Paths are
// the render model's project-relative display values; the signed token is the
// only Apply authority.
function buildAutoRenamePreviewJson(projectId, planModel) {
  return {
    status: 'success',
    projectId,
    categoryId: planModel.categoryId,
    category: {
      id: planModel.category?.id ?? planModel.categoryId,
      displayName: planModel.category?.displayName ?? null,
    },
    selectionMode: planModel.selectionMode,
    orderedAssetIds: [...planModel.orderedAssetIds],
    selectedAssetIds: Array.isArray(planModel.selectedAssetIds) ? [...planModel.selectedAssetIds] : [],
    counts: { ...planModel.counts },
    canApply: planModel.canApply === true,
    planToken: planModel.token,
    attemptId: planModel.attemptId,
    items: planModel.items.map((item) => ({
      assetId: item.assetId,
      status: item.status,
      currentRelativePath: item.currentRelativePath,
      proposedRelativePath: item.proposedRelativePath,
      currentFilename: item.currentFilename,
      proposedFilename: item.proposedFilename,
      blockedReason: item.blockedReason,
    })),
  };
}

function buildAutoRenameApplyJson(projectId, result) {
  const renamed = Number.isSafeInteger(result?.renamed) ? result.renamed : 0;
  const unchanged = Number.isSafeInteger(result?.unchanged) ? result.unchanged : 0;
  return {
    status: 'success',
    outcome: 'committed',
    message: describeAutoRenameSuccess(renamed, unchanged),
    projectId,
    renamed,
    unchanged,
    selected: Number.isSafeInteger(result?.selected) ? result.selected : renamed + unchanged,
    items: (Array.isArray(result?.items) ? result.items : []).map((item) => ({
      assetId: item.assetId,
      status: item.status,
      previousRelativePath: safeDisplayRelativePath(item.previousRelativePath),
      relativePath: safeDisplayRelativePath(item.relativePath),
    })),
  };
}

async function renderAutoRenameBrowserError({
  appName,
  project,
  projectId,
  req,
  res,
  next,
  workflowQueryService,
  pageDefaultsService,
  code = null,
  outcome = null,
  status,
  message,
  returnContext,
}) {
  if (isEnhancedAssetRequest(req)) return sendAutoRenameJsonError(res, status, code, message, outcome);
  if (status === 404) return next(createNotFound());

  let data;
  try {
    const presentation = resolveAssetBrowserPresentation(
      returnContext || {},
      pageDefaultsService,
      { projectId },
    );
    data = await buildAssetBrowserPageData(workflowQueryService, projectId, project, presentation);
    if (data) {
      data = {
        ...data,
        assets: await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat),
      };
    }
  } catch {
    const fallback = new Error('Auto Rename could not be completed. Please try again.');
    fallback.status = 500;
    return next(fallback);
  }
  if (!data) return next(createNotFound());

  try {
    return await res.status(status).render('projects/assets.njk', {
      appName,
      ...await buildBrowserRenderModel(project, data, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(returnContext)),
      query: {},
      error: null,
      archivedError: null,
      bulkNotice: null,
      moveNotice: null,
      assetActionNotice: null,
      autoRenameNotice: null,
      autoRenameError: { message },
      submittedSelectedAssetIds: [],
      submittedReleaseId: null,
    });
  } catch (renderErr) {
    return next(renderErr);
  }
}

function handleAutoRenameFailure(err, {
  operation,
  appName,
  project,
  projectId,
  req,
  res,
  next,
  workflowQueryService,
  pageDefaultsService,
  returnContext,
}) {
  const code = err && err.code;
  const undone = autoRenameUndone(err);
  const status = undone?.status ?? (code ? AUTO_RENAME_ERROR_STATUS[code] : undefined);
  if (status === 404 && !isEnhancedAssetRequest(req)) return next(createNotFound());
  if (status === 403 && !isEnhancedAssetRequest(req)) return next(Object.assign(new Error(undone.message), { status }));

  const messages = operation === 'preview' ? AUTO_RENAME_PREVIEW_MESSAGES : AUTO_RENAME_APPLY_MESSAGES;
  const message = undone?.message || messages[code]
    || (operation === 'preview'
      ? 'Auto Rename preview could not be generated. Please try again.'
      : 'Auto Rename could not be applied. Please try again.');
  const outcome = operation === 'apply' ? autoRenameApplyOutcome(err) : null;

  return renderAutoRenameBrowserError({
    appName,
    project,
    projectId,
    req,
    res,
    next,
    workflowQueryService,
    pageDefaultsService,
    code: undone?.code ?? (status ? code : 'AUTO_RENAME_UNEXPECTED'),
    outcome,
    status: status || 500,
    message,
    returnContext,
  });
}

/**
 * Same normalized-context redirect contract as buildAssetsRedirectUrl, but
 * pointing back at the single-asset viewer instead of the browser. Used
 * after a successful rename/move so the user lands back on the same asset
 * (by its current, possibly-unchanged id) with the same browser context and
 * a controlled notice code.
 *
 * @param {import('../services/workflow-query-service.js').WorkflowQueryService} workflowQueryService
 * @param {number} projectId
 * @param {number} assetId
 * @param {object} rawContext
 * @param {object} [extraQuery]
 */
async function buildAssetViewerRedirectUrl(workflowQueryService, projectId, assetId, rawContext, extraQuery = {}) {
  const query = await buildCanonicalContextQuery(workflowQueryService, projectId, rawContext, extraQuery);
  const search = buildAssetBrowserQueryString(query);
  return search ? `/projects/${projectId}/assets/${assetId}?${search}` : `/projects/${projectId}/assets/${assetId}`;
}

/**
 * Normalize the bulk-add form's `selectedAssetIds` field into a flat array
 * of strings. Mirrors the equivalent helper in routes/releases.js — kept as
 * a local copy since that one is not exported and the shape contract is
 * small and stable (string | string[] | undefined).
 * @param {unknown} raw
 * @returns {{ valid: boolean, ids: string[] }}
 */
function normalizeSelectedAssetIds(raw) {
  if (raw === undefined) return { valid: true, ids: [] };
  if (raw === null) return { valid: false, ids: [] };
  if (typeof raw === 'string') {
    if (raw === '') return { valid: true, ids: [] };
    return { valid: true, ids: [raw] };
  }
  if (Array.isArray(raw)) {
    for (const v of raw) {
      if (typeof v !== 'string' && typeof v !== 'number') return { valid: false, ids: [] };
    }
    return { valid: true, ids: raw.map(String) };
  }
  return { valid: false, ids: [] };
}

/**
 * Strict small-non-negative-integer check for untrusted query-string values
 * echoed back into a rendered page (scan/bulk result counts). Bounds the
 * digit count so a spoofed value cannot render an absurd or overflowing
 * number.
 * @param {unknown} value
 * @returns {boolean}
 */


/**
 * Human-readable message for a bulk-add failure notice. ReleaseValidationError
 * carries the actual field messages in `.errors`; its own `.message` is a
 * generic "Release validation failed" placeholder. Every other release-service
 * error class already has a descriptive `.message`.
 * @param {Error} err
 * @returns {string}
 */
function describeBulkError(err) {
  if (err && err.errors && typeof err.errors === 'object') {
    const values = Object.values(err.errors).filter((v) => typeof v === 'string');
    if (values.length > 0) return values.join(' ');
  }
  return err.message;
}



// ─── Phase: asset actions chunk 4 — rename/move HTTP integration ─────────

const ASSET_ACTION_NOTICE_CODES = new Set([
  'asset-renamed',
  'asset-moved',
  'primary-image-set',
  'primary-image-removed',
  'book-primary-image-set',
  'book-primary-image-removed',
  'asset_tags_updated',
]);





const PRIMARY_IMAGE_ERROR_STATUS = Object.freeze({
  [PRIMARY_IMAGE_ERROR_CODES.INVALID_ID]: 404,
  [PRIMARY_IMAGE_ERROR_CODES.PROJECT_NOT_FOUND]: 404,
  [PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED]: 409,
  [PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND]: 404,
  [PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING]: 409,
  [PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED]: 422,
  [PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED]: 409,
  [PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR]: 409,
  [PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR]: 500,
});

const PRIMARY_IMAGE_SOURCE_CHANGED_MESSAGE = 'This file changed while it was being checked. Try again once it is saved.';

const PRIMARY_IMAGE_ERROR_MESSAGES = Object.freeze({
  [PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED]: 'This project is archived and read-only.',
  [PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING]: 'This asset is missing from the last scan and cannot be selected as the primary image.',
  [PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED]: 'This asset type cannot be selected as the primary image.',
  [PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED]: PRIMARY_IMAGE_SOURCE_CHANGED_MESSAGE,
  [PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR]: 'The primary image changed before it could be removed.',
  [PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR]: 'The primary image operation could not be completed. Please try again.',
});

// ─── WP10A2: enhanced (Accept: application/json) primary-image actions ───
// The Edit Asset dialog on the Asset detail page submits the four existing
// Project/Book primary-image forms with Accept: application/json so the
// document stays mounted. The same identity checks and service calls run as
// for the native forms; only the answer differs. A refusal ('refused') is a
// route or service decision taken before anything was stored (the service
// throws it ahead of, or inside and rolling back, its transaction). Anything
// else may or may not have committed: it reports 'unknown' and claims neither.

const PRIMARY_IMAGE_JSON_MESSAGES = Object.freeze({
  projectMissing: 'This project no longer exists.',
  assetMissing: 'This asset no longer exists in this project.',
  bookMissing: 'This Book no longer exists.',
  projectUnknown: 'The primary image change could not be confirmed.',
  bookUnknown: 'The book primary image change could not be confirmed.',
});

function sendPrimaryImageJsonError(res, status, code, message, outcome = 'refused') {
  return res.status(status).json({ status: 'error', code, outcome, message });
}

// A malformed, unknown or foreign identity in the URL. `knownProjectId` is the
// project when it exists (so it is the asset that is missing from it).
function sendPrimaryImageIdentityRefusal(res, knownProjectId) {
  return knownProjectId === null
    ? sendPrimaryImageJsonError(res, 404, PRIMARY_IMAGE_ERROR_CODES.PROJECT_NOT_FOUND, PRIMARY_IMAGE_JSON_MESSAGES.projectMissing)
    : sendPrimaryImageJsonError(res, 404, PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND, PRIMARY_IMAGE_JSON_MESSAGES.assetMissing);
}

const PROJECT_PRIMARY_IMAGE_JSON_REFUSALS = new Set([
  PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED,
  PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING,
  PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED,
  PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED,
  PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR,
]);

function sendProjectPrimaryImageJsonFailure(res, err) {
  const code = err?.code;
  if (code === PRIMARY_IMAGE_ERROR_CODES.PROJECT_NOT_FOUND) {
    return sendPrimaryImageJsonError(res, 404, code, PRIMARY_IMAGE_JSON_MESSAGES.projectMissing);
  }
  // The service reports an asset of another project as not found.
  if (code === PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND || code === PRIMARY_IMAGE_ERROR_CODES.INVALID_ID) {
    return sendPrimaryImageJsonError(res, 404, PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND, PRIMARY_IMAGE_JSON_MESSAGES.assetMissing);
  }
  if (PROJECT_PRIMARY_IMAGE_JSON_REFUSALS.has(code)) {
    return sendPrimaryImageJsonError(res, PRIMARY_IMAGE_ERROR_STATUS[code], code, PRIMARY_IMAGE_ERROR_MESSAGES[code]);
  }
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return sendPrimaryImageJsonError(res, err.status, 'PRIMARY_IMAGE_FAILED', err.message);
  }
  // A database or unexpected error: no detail leaves the server.
  return sendPrimaryImageJsonError(res, 500, 'PRIMARY_IMAGE_FAILED', PRIMARY_IMAGE_JSON_MESSAGES.projectUnknown, 'unknown');
}

const BOOK_PRIMARY_IMAGE_JSON_REFUSALS = new Set([
  BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID,
  BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING,
  BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED,
  BOOK_PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED,
  BOOK_PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR,
]);

function sendBookPrimaryImageJsonFailure(res, err) {
  const code = err?.code;
  if (code === BOOK_PRIMARY_IMAGE_ERROR_CODES.BOOK_NOT_FOUND) {
    return sendPrimaryImageJsonError(res, 404, code, PRIMARY_IMAGE_JSON_MESSAGES.bookMissing);
  }
  if (code === BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND) {
    return sendPrimaryImageJsonError(res, 404, code, PRIMARY_IMAGE_JSON_MESSAGES.assetMissing);
  }
  if (BOOK_PRIMARY_IMAGE_JSON_REFUSALS.has(code)) {
    return sendPrimaryImageJsonError(res, BOOK_PRIMARY_IMAGE_ERROR_STATUS[code], code, BOOK_PRIMARY_IMAGE_ERROR_MESSAGES[code]);
  }
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return sendPrimaryImageJsonError(res, err.status, 'BOOK_PRIMARY_IMAGE_FAILED', err.message);
  }
  return sendPrimaryImageJsonError(res, 500, 'BOOK_PRIMARY_IMAGE_FAILED', PRIMARY_IMAGE_JSON_MESSAGES.bookUnknown, 'unknown');
}

// What the service acknowledged: the selection as its commit left it (the
// stored asset after a set; none after a matching clear). Eligibility and the
// dialog's controls are server rendered, so the page re-reads them by GET.
function buildProjectPrimaryImageJson(action, projectId, assetId, primaryAssetId) {
  return {
    status: 'success',
    outcome: 'committed',
    action,
    message: ASSET_ACTION_NOTICE_MESSAGES[action],
    projectId,
    assetId,
    primaryImage: { projectId, assetId: primaryAssetId },
    refreshRequired: true,
  };
}

function buildBookPrimaryImageJson(action, projectId, assetId, bookId, primaryAssetId) {
  return {
    status: 'success',
    outcome: 'committed',
    action,
    message: ASSET_ACTION_NOTICE_MESSAGES[action],
    projectId,
    assetId,
    bookId,
    primaryImage: { bookId, assetId: primaryAssetId },
    refreshRequired: true,
  };
}

async function handlePrimaryImageFailure(err, {
  appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
  projectId, assetId, previewProbe,
}) {
  const code = err && err.code;
  const status = code ? PRIMARY_IMAGE_ERROR_STATUS[code] : undefined;

  if (status === undefined) {
    return next(err);
  }
  if (status === 404) {
    return next(createNotFound());
  }

  const message = PRIMARY_IMAGE_ERROR_MESSAGES[code]
    || 'The primary image operation could not be completed. Please try again.';

  if (!res) {
    const controlled = new Error(message);
    controlled.status = status;
    return next(controlled);
  }

  let data;
  let primaryImageState;
  let assetTagEditor;
  try {
    data = await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.body);
    if (data) {
      const viewerEligibility = await probePrimaryImageViewerEligibility(data, previewProbe);
      primaryImageState = buildPrimaryImageViewerState(
        data,
        await projectPrimaryImageService.getPrimaryImage(projectId),
        viewerEligibility,
      );
      assetTagEditor = await getAssetTagEditorData(req, data.asset);
    }
  } catch (renderErr) {
    return next(renderErr);
  }
  if (!data) {
    return next(createNotFound());
  }

  return res.status(status).render('projects/asset-viewer.njk', {
    appName,
    ...await buildAssetViewerRenderModel(data, {
      ...primaryImageState,
      ...assetTagEditor,
      assetEditDialogOpen: true,
      formError: { message },
    }, req, workflowQueryService, assetWorkflowMetadataService),
  });
}

const BOOK_PRIMARY_IMAGE_ERROR_STATUS = Object.freeze({
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID]: 422,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.BOOK_NOT_FOUND]: 404,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND]: 404,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING]: 422,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED]: 422,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED]: 409,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR]: 409,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR]: 500,
});

const BOOK_PRIMARY_IMAGE_ERROR_MESSAGES = Object.freeze({
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID]: 'Choose a valid book.',
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING]: 'This asset is missing from the last scan and cannot be selected as a book primary image.',
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED]: 'This asset type cannot be selected as a book primary image.',
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.SOURCE_CHANGED]: PRIMARY_IMAGE_SOURCE_CHANGED_MESSAGE,
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR]: 'The book primary image changed before it could be removed.',
  [BOOK_PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR]: 'The book primary image operation could not be completed. Please try again.',
});

async function handleBookPrimaryImageFailure(err, {
  appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
  projectId, assetId, previewProbe,
}) {
  const code = err && err.code;
  const status = code ? BOOK_PRIMARY_IMAGE_ERROR_STATUS[code] : undefined;

  if (status === undefined) {
    return next(err);
  }
  if (status === 404) {
    return next(createNotFound());
  }

  const message = BOOK_PRIMARY_IMAGE_ERROR_MESSAGES[code]
    || 'The book primary image operation could not be completed. Please try again.';

  let data;
  let primaryImageState;
  let assetTagEditor;
  try {
    data = await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.body);
    if (data) {
      const viewerEligibility = await probePrimaryImageViewerEligibility(data, previewProbe);
      primaryImageState = buildPrimaryImageViewerState(
        data,
        await projectPrimaryImageService.getPrimaryImage(projectId),
        viewerEligibility,
      );
      assetTagEditor = await getAssetTagEditorData(req, data.asset);
    }
  } catch (renderErr) {
    return next(renderErr);
  }
  if (!data) {
    return next(createNotFound());
  }

  return res.status(status).render('projects/asset-viewer.njk', {
    appName,
    ...await buildAssetViewerRenderModel(data, {
      ...primaryImageState,
      ...assetTagEditor,
      assetEditDialogOpen: true,
      formError: { message },
    }, req, workflowQueryService, assetWorkflowMetadataService),
  });
}

// ─── Phase: asset list actions — batch move ──────────────────────────────

const BATCH_ASSET_ACTION_ERROR_STATUS = {
  NATIVE_PATH_PENDING: 409,
  NO_ASSETS_SELECTED: 422,
  INVALID_ASSET_SELECTION: 422,
  BATCH_PRECHECK_FAILED: 422,
  BATCH_DESTINATION_CONFLICT: 409,
  BATCH_DUPLICATE_DESTINATION: 409,
  PROJECT_NOT_FOUND: 404,
  PROJECT_ARCHIVED: 409,
  PROJECT_BUSY: 409,
  PROJECT_DIRECTORY_UNSAFE: 500,
  BATCH_PARTIAL_FAILURE: 500,
  BATCH_RECOVERY_REQUIRED: 500,
};

const BATCH_ASSET_ACTION_ERROR_MESSAGES = {
  NATIVE_PATH_PENDING: NATIVE_PATH_PENDING_MESSAGE,
  NO_ASSETS_SELECTED: 'Select at least one asset to move.',
  INVALID_ASSET_SELECTION: 'Invalid asset selection.',
  BATCH_PRECHECK_FAILED: 'One or more selected assets cannot be moved to that destination.',
  BATCH_DESTINATION_CONFLICT: 'Destination already exists for one or more selected assets.',
  BATCH_DUPLICATE_DESTINATION: 'Two or more selected assets have the same filename and would conflict at the destination.',
  PROJECT_ARCHIVED: 'This project is archived and read-only.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  PROJECT_DIRECTORY_UNSAFE: 'The operation could not be completed. Please try again.',
  BATCH_PARTIAL_FAILURE: 'A failure occurred before all assets could be moved.',
  BATCH_RECOVERY_REQUIRED: 'A file was moved on disk, but the database could not be updated. Inspect the project folder before scanning.',
};

function describeBatchMoveError(err) {
  const code = err && err.code;
  const ctx = err && err.batchContext;
  if ((code === 'BATCH_PARTIAL_FAILURE' || code === 'BATCH_RECOVERY_REQUIRED') && ctx) {
    const suffix = code === 'BATCH_RECOVERY_REQUIRED'
      ? ' Inspect the project folder before scanning.'
      : '';
    return `Moved ${ctx.movedCount} of ${ctx.requestedCount} asset${ctx.requestedCount !== 1 ? 's' : ''} before a failure occurred.${suffix}`;
  }
  return BATCH_ASSET_ACTION_ERROR_MESSAGES[code] || 'The operation could not be completed.';
}

const COPY_ASSET_ACTION_ERROR_STATUS = {
  NATIVE_PATH_PENDING: 409,
  INVALID_ASSET_SELECTION: 422,
  COPY_PRECHECK_FAILED: 422,
  COPY_DESTINATION_CONFLICT: 409,
  COPY_DUPLICATE_DESTINATION: 409,
  COPY_FILESYSTEM_OPERATION_FAILED: 500,
  COPY_RECOVERY_REQUIRED: 500,
  PROJECT_NOT_FOUND: 404,
  PROJECT_ARCHIVED: 409,
  PROJECT_BUSY: 409,
  PROJECT_DIRECTORY_UNSAFE: 500,
};

const COPY_ASSET_ACTION_ERROR_MESSAGES = {
  NATIVE_PATH_PENDING: NATIVE_PATH_PENDING_MESSAGE,
  INVALID_ASSET_SELECTION: 'Invalid asset selection.',
  COPY_PRECHECK_FAILED: 'One or more selected assets cannot be copied to that destination.',
  COPY_DESTINATION_CONFLICT: 'Destination already exists for one or more selected assets.',
  COPY_DUPLICATE_DESTINATION: 'Two or more selected assets have the same filename and would conflict at the destination.',
  COPY_FILESYSTEM_OPERATION_FAILED: 'The selected files could not be copied. No copied files were retained.',
  COPY_RECOVERY_REQUIRED: 'Files were copied, but CreatorCrate could not safely finish or clean up the batch. Inspect the project folder before scanning.',
  PROJECT_ARCHIVED: 'This project is archived and read-only.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  PROJECT_DIRECTORY_UNSAFE: 'The operation could not be completed. Please try again.',
};

function describeBatchCopyError(err) {
  const code = err && err.code;
  return COPY_ASSET_ACTION_ERROR_MESSAGES[code] || 'The copy operation could not be completed.';
}

const DELETE_ASSET_ACTION_ERROR_STATUS = {
  NATIVE_PATH_PENDING: 409,
  NO_ASSETS_SELECTED: 422,
  INVALID_ASSET_SELECTION: 422,
  DELETE_PUBLISHED_RELEASE_ASSET: 409,
  DELETE_PRECHECK_FAILED: 422,
  DELETE_FILESYSTEM_OPERATION_FAILED: 500,
  DELETE_DATABASE_OPERATION_FAILED: 500,
  DELETE_RECOVERY_REQUIRED: 500,
  PROJECT_NOT_FOUND: 404,
  PROJECT_ARCHIVED: 409,
  PROJECT_BUSY: 409,
  PROJECT_DIRECTORY_UNSAFE: 500,
};

// The Asset detail Delete form's reviewed-state field (asset-delete-review.js).
const ASSET_DELETE_REVIEW_FIELD = 'deleteReview';
// The Asset detail Rename and Move forms' reviewed-state field (F2B): the same
// token, for the asset state those forms were rendered (or refreshed) from.
const ASSET_REVIEW_FIELD = 'assetReview';

const DELETE_ASSET_ACTION_ERROR_MESSAGES = {
  NATIVE_PATH_PENDING: NATIVE_PATH_PENDING_MESSAGE,
  NO_ASSETS_SELECTED: 'Select at least one asset to delete.',
  INVALID_ASSET_SELECTION: 'Invalid asset selection.',
  DELETE_PUBLISHED_RELEASE_ASSET: 'One or more selected assets are associated with a published release and cannot be deleted.',
  DELETE_PRECHECK_FAILED: 'One or more selected assets cannot be deleted.',
  DELETE_FILESYSTEM_OPERATION_FAILED: 'The selected files could not be deleted. No selected files were removed.',
  DELETE_DATABASE_OPERATION_FAILED: 'The selected files were restored because CreatorCrate could not remove all indexed asset records.',
  DELETE_RECOVERY_REQUIRED: 'Deletion could not be completed safely. Inspect the project folder before scanning.',
  PROJECT_ARCHIVED: 'This project is archived and read-only.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  PROJECT_DIRECTORY_UNSAFE: 'The operation could not be completed. Please try again.',
};

function describeBatchDeleteError(err) {
  const code = err && err.code;
  return DELETE_ASSET_ACTION_ERROR_MESSAGES[code] || 'The delete operation could not be completed.';
}

// Deliberate, explicit whitelist of every AssetActionError code this route
// layer knows how to handle, plus one route-local code (destinationCategory
// form parsing, which never reaches the service). A code not in this map is
// always treated as unexpected and passed to the existing application error
// middleware — never rendered directly, so an error object from anywhere
// else in the stack can never be misinterpreted as one of these.
const ASSET_ACTION_ERROR_STATUS = {
  // 422 — malformed direct user input, never passed to the service.
  INVALID_FILENAME: 422,
  INVALID_ORIGIN: 422,
  DESTINATION_CATEGORY_MALFORMED: 422,

  // 404 — existing not-found convention. Cross-project asset/category
  // access resolves to the same code as "unknown", so neither leaks
  // whether the id exists elsewhere.
  PROJECT_NOT_FOUND: 404,
  ASSET_NOT_FOUND: 404,

  // 409 — state conflicts. The request was well-formed; the current
  // project/asset/filesystem/category state does not allow it right now.
  PROJECT_ARCHIVED: 409,
  NATIVE_PATH_PENDING: 409,
  ASSET_MISSING: 409,
  SOURCE_MISSING: 409,
  SOURCE_SYMLINK: 409,
  SOURCE_NOT_REGULAR: 409,
  DESTINATION_CONFLICT: 409,
  DESTINATION_CATEGORY_INVALID: 409,
  DESTINATION_CATEGORY_DISABLED: 409,
  DESTINATION_DIRECTORY_MISSING: 409,
  DESTINATION_DIRECTORY_UNSAFE: 409,
  UNCHANGED_LOCATION: 409,
  CASE_ONLY_RENAME_UNSUPPORTED: 409,
  PROJECT_BUSY: 409,

  // 500 — operational failure. Nothing the user submitted was wrong; the
  // filesystem/service could not complete the operation. RECOVERY_REQUIRED
  // specifically means the filesystem may now be in a state the database
  // does not reflect — its message says so explicitly.
  FILESYSTEM_OPERATION_FAILED: 500,
  RECOVERY_REQUIRED: 500,
  PROJECT_DIRECTORY_UNSAFE: 500,
  SOURCE_PATH_UNSAFE: 500,

  // Permanent deletion reuses the same viewer failure renderer as rename and
  // move, but has codes of its own.
  ...DELETE_ASSET_ACTION_ERROR_STATUS,

  // Asset detail Delete only: the request named no valid reviewed state (422,
  // never sent to Core), or the asset was renamed, moved or replaced after
  // that review (409, with everything as it was).
  DELETE_REVIEW_INVALID: 422,
  DELETE_STALE_ASSET: 409,

  // Asset detail Rename and Move (F2B): the same two refusals. Neither is a
  // filesystem failure; both are decided before anything is touched.
  ASSET_REVIEW_INVALID: 422,
  ASSET_REVIEW_STALE: 409,
};

const ASSET_ACTION_ERROR_MESSAGES = {
  DELETE_REVIEW_INVALID: 'This Delete request does not identify the asset version you reviewed, so nothing was deleted. Reload the page and try again.',
  DELETE_STALE_ASSET: 'This asset was renamed, moved or replaced after the deletion was reviewed, so it was not deleted. Review the asset as it is now and delete it again if you still want to.',
  INVALID_FILENAME: 'Enter a valid filename.',
  INVALID_ORIGIN: 'The requested action origin is not supported.',
  DESTINATION_CATEGORY_MALFORMED: 'Choose a valid destination.',
  NATIVE_PATH_PENDING: NATIVE_PATH_PENDING_MESSAGE,
  PROJECT_ARCHIVED: 'This project is archived and read-only.',
  ASSET_MISSING: 'This asset is missing from the last scan and cannot be renamed or moved.',
  SOURCE_MISSING: 'The source file is missing from disk.',
  SOURCE_SYMLINK: 'The source file cannot be modified.',
  SOURCE_NOT_REGULAR: 'The source path is not a regular file.',
  DESTINATION_CONFLICT: 'Destination already exists.',
  DESTINATION_CATEGORY_INVALID: 'The selected category is not available for this project.',
  DESTINATION_CATEGORY_DISABLED: 'The selected category is disabled or unavailable.',
  DESTINATION_DIRECTORY_MISSING: 'The destination directory is unavailable.',
  DESTINATION_DIRECTORY_UNSAFE: 'The destination directory is unavailable.',
  CASE_ONLY_RENAME_UNSUPPORTED: 'Case-only renames are not supported.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  FILESYSTEM_OPERATION_FAILED: 'The operation could not be completed. Please try again.',
  RECOVERY_REQUIRED: 'The file was moved on disk, but CreatorCrate could not finish updating its records. Inspect the project folder before scanning or trying again.',
  PROJECT_DIRECTORY_UNSAFE: 'The operation could not be completed. Please try again.',
  SOURCE_PATH_UNSAFE: 'The operation could not be completed. Please try again.',

  // Keep these fixed and path-free: service messages can contain asset IDs or
  // filesystem details that must never be rendered directly by the route.
  ...DELETE_ASSET_ACTION_ERROR_MESSAGES,
};

/**
 * Fixed, concise user-facing message for a known asset-action error code.
 * UNCHANGED_LOCATION reads differently for rename vs. move — every other
 * code's message is action-independent.
 * @param {string} code
 * @param {'rename'|'move'|'delete'} action
 * @returns {string}
 */
function describeAssetActionError(code, action) {
  if (code === 'UNCHANGED_LOCATION') {
    return action === 'move' ? 'That destination is unchanged.' : 'That filename is unchanged.';
  }
  if (code === 'ASSET_REVIEW_INVALID') {
    return `This request does not identify the asset version you reviewed, so the file was not ${action === 'move' ? 'moved' : 'renamed'}. Reload the page and try again.`;
  }
  if (code === 'ASSET_REVIEW_STALE') {
    return `This asset was renamed, moved or replaced after this change was reviewed, so it was not ${action === 'move' ? 'moved' : 'renamed'}. Review the asset as it is now and submit the change again if you still want to.`;
  }
  if (action === 'delete' && code === 'DELETE_PUBLISHED_RELEASE_ASSET') {
    return 'This asset is associated with a published release and cannot be permanently deleted.';
  }
  if (action === 'delete' && (code === 'DELETE_PRECHECK_FAILED' || code === 'ASSET_MISSING')) {
    return 'This asset cannot be deleted because it is missing or inaccessible.';
  }
  return ASSET_ACTION_ERROR_MESSAGES[code] || 'The operation could not be completed. Please try again.';
}

/**
 * Parse the move form's `destinationCategory` field against the exact
 * contract: "uncategorized" -> the exported UNCATEGORIZED sentinel, a
 * canonical positive-integer string -> that number. Everything else
 * (empty, zero, negative, decimal, mixed-numeric, arbitrary text, slugs,
 * any other sentinel-like text) is rejected here — never forwarded to
 * assetActionClient.moveAsset as a raw string. Reuses the same strict
 * positive-integer contract as parseId (reject leading zeros, non-digit
 * characters, and any value that does not round-trip exactly).
 * @param {unknown} raw
 * @returns {{ ok: boolean, value: number|typeof UNCATEGORIZED|null }}
 */
function parseDestinationCategoryField(raw) {
  if (raw === 'uncategorized') return { ok: true, value: UNCATEGORIZED };
  if (typeof raw !== 'string') return { ok: false, value: null };
  const id = parseId(raw);
  if (id === null) return { ok: false, value: null };
  return { ok: true, value: id };
}

// ─── WP10A3-A: enhanced (Accept: application/json) Rename and Move ───────
// The Edit Asset dialog submits the existing Rename and Move forms with
// Accept: application/json so the Asset detail document stays mounted. The
// same parsing, identity checks and assetActionClient calls run as for the
// native forms; only the answer differs. Rename and Move update the same asset
// row in place (same id, same project), so the Asset detail URL stays valid.
//
// `outcome` says what the server knows happened:
//   committed          — the file and its record were updated (200).
//   refused            — refused, with every file where it was (4xx).
//   failed             — an operational failure after which nothing is changed:
//                        the file did not move, or went back (500), or Core
//                        could not be asked now (503).
//   recovery-required  — the file moved on disk but its record could not be
//                        updated, nor the file put back; the database still
//                        shows the old location (500).
//   unknown            — anything else: it may or may not have changed (500).
// No service message, path or stack leaves the server: messages are the fixed
// ones the native viewer renders.

const ASSET_FILE_FAILED_CODES = new Set([
  'FILESYSTEM_OPERATION_FAILED',
  'PROJECT_DIRECTORY_UNSAFE',
  'SOURCE_PATH_UNSAFE',
]);

const ASSET_ACTION_NOT_AUTHORIZED = 'This page is no longer allowed to change the asset. Reload it and try again.';

const notAuthorized = () => Object.assign(new Error(ASSET_ACTION_NOT_AUTHORIZED), { status: 403 });

const ASSET_FILE_JSON_MESSAGES = Object.freeze({
  projectMissing: 'This project no longer exists.',
  assetMissing: 'This asset no longer exists in this project.',
  ownership: 'CreatorCrate could not verify that the project folder belongs to this project.',
  renameUnknown: 'The rename could not be confirmed.',
  moveUnknown: 'The move could not be confirmed.',
});

function sendAssetFileJsonError(res, status, code, message, outcome) {
  return res.status(status).json({
    status: 'error',
    code,
    outcome,
    message,
    ...(outcome === 'recovery-required' ? { recoveryRequired: true } : {}),
  });
}

// A malformed, unknown or foreign identity in the URL. The project is named
// missing only when it does not exist; otherwise it is the asset.
async function sendAssetFileIdentityRefusal(res, projectService, projectId) {
  const projectExists = projectId !== null && Boolean(await projectService?.find?.(projectId));
  return projectExists
    ? sendAssetFileJsonError(res, 404, 'ASSET_NOT_FOUND', ASSET_FILE_JSON_MESSAGES.assetMissing, 'refused')
    : sendAssetFileJsonError(res, 404, 'PROJECT_NOT_FOUND', ASSET_FILE_JSON_MESSAGES.projectMissing, 'refused');
}

function sendAssetFileJsonFailure(res, err, action) {
  const code = err?.code;
  // Core proves the project's folder its own before any file is touched.
  if (err instanceof ProjectOwnershipError) {
    return sendAssetFileJsonError(res, 409, 'PROJECT_OWNERSHIP_UNAVAILABLE', ASSET_FILE_JSON_MESSAGES.ownership, 'refused');
  }
  if (refusesAuthority(err)) {
    return sendAssetFileJsonError(res, 403, 'ASSET_ACTION_NOT_AUTHORIZED', `${ASSET_ACTION_NOT_AUTHORIZED} Nothing was changed.`, 'refused');
  }
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return sendAssetFileJsonError(res, err.status, 'ASSET_ACTION_UNAVAILABLE', err.message, 'failed');
  }
  const status = typeof code === 'string' && Object.hasOwn(ASSET_ACTION_ERROR_STATUS, code)
    ? ASSET_ACTION_ERROR_STATUS[code]
    : undefined;
  if (status === 404) {
    // The service reports an asset of another project as not found.
    return code === 'PROJECT_NOT_FOUND'
      ? sendAssetFileJsonError(res, 404, code, ASSET_FILE_JSON_MESSAGES.projectMissing, 'refused')
      : sendAssetFileJsonError(res, 404, 'ASSET_NOT_FOUND', ASSET_FILE_JSON_MESSAGES.assetMissing, 'refused');
  }
  if (code === 'RECOVERY_REQUIRED') {
    return sendAssetFileJsonError(res, 500, code, describeAssetActionError(code, action), 'recovery-required');
  }
  if (status !== undefined && status < 500) {
    return sendAssetFileJsonError(res, status, code, describeAssetActionError(code, action), 'refused');
  }
  if (ASSET_FILE_FAILED_CODES.has(code)) {
    return sendAssetFileJsonError(res, 500, code, describeAssetActionError(code, action), 'failed');
  }
  return sendAssetFileJsonError(
    res,
    500,
    'ASSET_ACTION_FAILED',
    action === 'move' ? ASSET_FILE_JSON_MESSAGES.moveUnknown : ASSET_FILE_JSON_MESSAGES.renameUnknown,
    'unknown',
  );
}

// What the service acknowledged: the updated record as its commit left it.
// The rest of the page (location, preview URLs, filter context) is server
// rendered, so the page re-reads it with a GET of its own URL.
async function buildAssetFileActionJson(action, projectId, asset, origin, workflowQueryService, rawContext) {
  let viewerUrl = null;
  try {
    viewerUrl = await buildAssetViewerRedirectUrl(workflowQueryService, projectId, asset.id, rawContext);
  } catch {
    // The change has committed; a context that cannot be normalized now only
    // omits the canonical URL, it never turns the success into an error.
  }
  const categoryId = asset.category_id ?? null;
  return {
    status: 'success',
    outcome: 'committed',
    action,
    message: ASSET_ACTION_NOTICE_MESSAGES[action],
    projectId,
    assetId: asset.id,
    ...(action === 'asset-renamed' ? { origin } : {}),
    asset: {
      id: asset.id,
      filename: asset.filename,
      extension: asset.extension ?? null,
      categoryId,
      destinationCategory: categoryId === null ? 'uncategorized' : String(categoryId),
    },
    viewerUrl,
    refreshRequired: true,
  };
}

// ─── WP10A3-B: enhanced (Accept: application/json) Delete ─────────────────
// Unlike Rename and Move, a Delete removes the asset row, so its Asset detail
// URL no longer names a surviving record. `outcome` says what the server knows:
//   deleted                     — record removed and its staged file removed (200).
//   refused                     — refused before any file was touched (4xx).
//   failed                      — failed before anything was removed, or the
//                                 file was put back and its record kept:
//                                 nothing changed (500); or Core could not be
//                                 asked now (503).
//   deleted-cleanup-incomplete  — the record was removed, but its file is left
//                                 in the project's private deletion staging
//                                 folder (500, recoveryRequired).
//   recovery-required           — the record remains, but the file it had
//                                 staged could not be put back (500).
//   unknown                     — anything else (500).
// DELETE_RECOVERY_REQUIRED covers both of the recovery cases; they are told
// apart by whether the row exists, read straight after Core told of it.
// Messages are fixed: no internal message, path, staging name or stack is sent.

const ASSET_DELETE_FAILED_CODES = new Set([
  'DELETE_FILESYSTEM_OPERATION_FAILED',
  'DELETE_DATABASE_OPERATION_FAILED',
  'PROJECT_DIRECTORY_UNSAFE',
]);

const ASSET_DELETE_JSON_MESSAGES = Object.freeze({
  deleted: 'The asset was deleted.',
  missing: 'This asset no longer exists in this project. It may have been deleted elsewhere.',
  DELETE_FILESYSTEM_OPERATION_FAILED: 'The file could not be deleted. Nothing was removed.',
  DELETE_DATABASE_OPERATION_FAILED: 'The asset could not be deleted. Its file was restored and nothing was removed.',
  PROJECT_DIRECTORY_UNSAFE: 'The asset could not be deleted. Nothing was removed.',
  cleanupIncomplete: 'The asset was deleted from CreatorCrate, but its file could not be fully removed: it may remain in a hidden folder whose name starts with “.creatorcrate-delete-” in the project folder. Inspect the project folder before scanning.',
  recoveryRequired: 'The asset was not deleted, but CreatorCrate could not safely put its file back after the deletion failed. The asset’s record remains. Inspect the project folder before scanning.',
  unknown: 'The deletion could not be confirmed.',
});

/** 'present' | 'absent' | 'unknown' — a read-only observation of one asset record. */
async function readAssetRecordPresence(workflowQueryService, projectId, assetId) {
  try {
    return await workflowQueryService.hasProjectAsset(projectId, assetId) ? 'present' : 'absent';
  } catch {
    return 'unknown';
  }
}

// The Project Assets destination for a deleted asset, built by the same
// canonical builder as the native redirect. A context that cannot be built
// falls back to the bare Project Assets route; it never undoes the outcome.
async function safeAssetsUrl(build, projectId) {
  try {
    return await build();
  } catch {
    return `/projects/${projectId}/assets`;
  }
}

async function buildAssetDeleteJson(projectId, assetId, result, buildUrl) {
  return {
    status: 'success',
    outcome: 'deleted',
    action: 'asset-deleted',
    message: ASSET_DELETE_JSON_MESSAGES.deleted,
    projectId,
    assetId,
    deletedAssetIds: Array.isArray(result?.deletedAssetIds) ? result.deletedAssetIds : [assetId],
    cleanup: 'complete',
    assetsUrl: await safeAssetsUrl(buildUrl, projectId),
  };
}

async function sendAssetDeleteJsonFailure(res, err, {
  projectId, assetId, record, projectExists, assetsUrl,
}) {
  const code = err?.code;
  const send = (status, body) => res.status(status).json({ status: 'error', ...body });
  if (err instanceof ProjectOwnershipError) {
    return send(409, { code: 'PROJECT_OWNERSHIP_UNAVAILABLE', outcome: 'refused', message: ASSET_FILE_JSON_MESSAGES.ownership });
  }
  if (refusesAuthority(err)) {
    return send(403, { code: 'ASSET_ACTION_NOT_AUTHORIZED', outcome: 'refused', message: `${ASSET_ACTION_NOT_AUTHORIZED} Nothing was changed.` });
  }
  if (err instanceof CatalogueChangeError && err.disposition === 'not_performed') {
    return send(err.status, { code: 'ASSET_ACTION_UNAVAILABLE', outcome: 'failed', message: err.message });
  }
  if (code === 'DELETE_RECOVERY_REQUIRED') {
    if (record === 'absent') {
      return send(500, {
        code,
        outcome: 'deleted-cleanup-incomplete',
        recoveryRequired: true,
        assetDeleted: true,
        projectId,
        assetId,
        cleanup: 'incomplete',
        message: ASSET_DELETE_JSON_MESSAGES.cleanupIncomplete,
        assetsUrl: await safeAssetsUrl(assetsUrl, projectId),
      });
    }
    if (record === 'present') {
      return send(500, {
        code, outcome: 'recovery-required', recoveryRequired: true, message: ASSET_DELETE_JSON_MESSAGES.recoveryRequired,
      });
    }
    return send(500, { code: 'ASSET_DELETE_UNCONFIRMED', outcome: 'unknown', message: ASSET_DELETE_JSON_MESSAGES.unknown });
  }
  if (code === 'PROJECT_NOT_FOUND' || !projectExists) {
    return send(404, { code: 'PROJECT_NOT_FOUND', outcome: 'refused', message: ASSET_FILE_JSON_MESSAGES.projectMissing });
  }
  // An unknown or foreign asset is one that cannot be deleted.
  if (code === 'DELETE_PRECHECK_FAILED' && record === 'absent') {
    return send(404, { code: 'ASSET_NOT_FOUND', outcome: 'refused', message: ASSET_DELETE_JSON_MESSAGES.missing });
  }
  const status = typeof code === 'string' && Object.hasOwn(ASSET_ACTION_ERROR_STATUS, code)
    ? ASSET_ACTION_ERROR_STATUS[code]
    : undefined;
  if (status !== undefined && status < 500) {
    return send(status, { code, outcome: 'refused', message: describeAssetActionError(code, 'delete') });
  }
  if (ASSET_DELETE_FAILED_CODES.has(code)) {
    return send(500, { code, outcome: 'failed', message: ASSET_DELETE_JSON_MESSAGES[code] });
  }
  return send(500, { code: 'ASSET_DELETE_UNCONFIRMED', outcome: 'unknown', message: ASSET_DELETE_JSON_MESSAGES.unknown });
}

async function probePrimaryImageViewerEligibility(data, previewProbe) {
  if (isPrimaryImageAssetUsable(data.asset)) return true;

  const classification = classifyPreviewable(data.asset);
  if (
    !data.asset?.is_present
    || !classification.supported
    || classification.kind !== 'krita'
    || classification.extension !== 'kra'
    || typeof previewProbe !== 'function'
  ) {
    return false;
  }

  try {
    const result = await previewProbe(data.project, data.asset);
    return result?.quality === 'merged';
  } catch {
    // Viewer eligibility is a presentation hint. A probe failure must not
    // expose archive or filesystem details or make the viewer fail closed.
    return false;
  }
}

function buildPrimaryImageViewerState(data, selectedAsset, isEligiblePresentImage = isPrimaryImageAssetUsable(data.asset)) {
  const projectIsArchived = isProjectArchived(data.project);
  const assetBelongsToProject = data.asset.project_id === data.project.id;
  const isPrimaryImage = Boolean(selectedAsset && selectedAsset.id === data.asset.id);
  const isEligible = assetBelongsToProject && isEligiblePresentImage;

  return {
    isPrimaryImage,
    isPrimaryImageAvailable: isPrimaryImage && isEligible,
    canSetAsPrimaryImage: !projectIsArchived && !isPrimaryImage && isEligible,
    canRemovePrimaryImage: !projectIsArchived && isPrimaryImage,
    canSetAsBookPrimaryImage: isEligible,
  };
}

/**
 * Build the Assets-page model with the complete category ordering surface for
 * default numeric-category controls, and the ordinary browser surface when a
 * numeric category request uses meaningful search or non-default sorting.
 */






async function buildAssetWorkflowInspectionRenderModel(asset, assetWorkflowMetadataService) {
  if (typeof assetWorkflowMetadataService?.getWorkflowMetadata !== 'function') {
    return { status: 'inspection-failure' };
  }

  try {
    const metadata = await assetWorkflowMetadataService.getWorkflowMetadata(asset.id);
    if (!metadata) return { status: 'none' };

    return {
      status: 'detected',
      metadataKey: metadata.metadataKey,
      tokens: presentWorkflowJson(metadata.workflow),
    };
  } catch {
    // Inspection errors are intentionally distinguishable from a successful
    // inspection that found no workflow, without exposing storage details.
    return { status: 'inspection-failure' };
  }
}

async function buildAssetImageDimensionsRenderModel(asset, project, assetWorkflowMetadataService) {
  if (typeof assetWorkflowMetadataService?.getImageDimensions !== 'function') return null;

  try {
    return await assetWorkflowMetadataService.getImageDimensions(asset, project);
  } catch {
    return null;
  }
}

/**
 * Shared render-model fields for the asset viewer — used by the GET route
 * and by every controlled-failure re-render, so both stay in sync as the
 * viewer model grows. `overrides` layers success/failure-specific fields
 * (notice, formError, submitted form values) over the defaults.
 * @param {object} data - workflowQueryService.getProjectAssetViewer(...) result
 * @param {object} [overrides]
 */
export async function buildAssetViewerRenderModel(
  data,
  overrides = {},
  req,
  workflowQueryService,
  assetWorkflowMetadataService,
) {
  const workflowInspection = await buildAssetWorkflowInspectionRenderModel(
    data.asset,
    assetWorkflowMetadataService,
  );
  const imageDimensions = await buildAssetImageDimensionsRenderModel(
    data.asset,
    data.project,
    assetWorkflowMetadataService,
  );

  return {
    project: data.project,
    asset: { ...data.asset, imageDimensions },
    assetTags: [],
    assetTagOptions: [],
    selectedAssetTagIds: [],
    ...await getBookPrimaryImageEditorData(req, data.asset.id),
    context: data.context,
    workflowInspection,
    assetEditDialogOpen: req?.query?.edit === '1',
    assetEditDialogUrl: await buildAssetViewerRedirectUrl(
      workflowQueryService,
      data.project.id,
      data.asset.id,
      data.context,
      { edit: 1 },
    ),
    filters: data.filters,
    contextFields: ASSET_BROWSER_CONTEXT_FIELDS,
    filteredOut: data.filteredOut,
    filteredPosition: data.filteredPosition,
    filteredTotal: data.filteredTotal,
    currentPage: data.currentPage,
    previousAssetLink: data.previousAssetLink,
    nextAssetLink: data.nextAssetLink,
    backToAssetsLink: data.backToAssetsLink,
    releaseNavigation: data.releaseNavigation,
    enabledCategories: data.enabledCategories,
    canMutate: data.canMutate,
    // The Delete form's reviewed-state token for the row this page renders.
    assetDeleteReviewField: ASSET_DELETE_REVIEW_FIELD,
    assetDeleteReview: assetDeleteReviewToken(data.asset),
    // The Rename and Move forms' reviewed-state token (F2B), for the same row.
    assetReviewField: ASSET_REVIEW_FIELD,
    assetReview: assetReviewToken(data.asset),
    canManageTags: !isProjectArchived(data.project),
    openLocallyUri: buildOpenLocallyUri({
      windowsRoot: req ? getOpenLocallySettingsService(req).getWindowsProjectsPath() : null,
      projectDir: data.project.project_dir,
      assetRelativePath: data.asset.relative_path,
    }),
    notice: null,
    noticeMessage: null,
    formError: null,
    submittedFilename: data.asset.filename,
    submittedDestinationCategory: data.asset.category_id != null ? String(data.asset.category_id) : 'uncategorized',
    ...overrides,
  };
}

/**
 * Map a rename/move/delete failure to a controlled HTTP response.
 *
 * - An unrecognized code (not in ASSET_ACTION_ERROR_STATUS) is always
 *   unexpected — passed to `next(err)` so the existing application error
 *   middleware handles it. No AssetActionError code and no filesystem/SQL
 *   detail is ever rendered directly.
 * - PROJECT_NOT_FOUND/ASSET_NOT_FOUND use the existing not-found path.
 * - Viewer-origin failures re-render the viewer directly (never a redirect)
 *   with the submitted form value preserved.
 * - Assets-origin rename failures re-render the browser with the normalized
 *   context and the submitted filename attached to the affected row/card.
 * - If the viewer itself can no longer be rebuilt (the project/asset
 *   vanished between the failed action and this re-render), that also
 *   falls back to the existing not-found behavior rather than a second,
 *   unrelated exception.
 *
 * @param {{code?: string}} err
 * @param {object} ctx
 * @param {string} ctx.appName
 * @param {import('../services/workflow-query-service.js').WorkflowQueryService} ctx.workflowQueryService
 * @param {ReturnType<import('../services/project-primary-image-service.js').createProjectPrimaryImageService>} ctx.projectPrimaryImageService
 * @param {import('express').Request} ctx.req
 * @param {import('express').Response} ctx.res
 * @param {import('express').NextFunction} ctx.next
 * @param {object} [ctx.project]
 * @param {number} ctx.projectId
 * @param {number} ctx.assetId
 * @param {'rename'|'move'|'delete'} ctx.action
 * @param {'assets'|'viewer'} [ctx.origin]
 * @param {string} [ctx.submittedFilename]
 * @param {string} [ctx.submittedDestinationCategory]
 */
async function handleAssetActionFailure(err, {
  appName, workflowQueryService, assetWorkflowMetadataService, projectPrimaryImageService, req, res, next,
  pageDefaultsService,
  project, projectId, assetId, action, origin = 'viewer',
  submittedFilename, submittedDestinationCategory, previewProbe,
}) {
  const code = err && err.code;
  const status = code ? ASSET_ACTION_ERROR_STATUS[code] : undefined;

  if (refusesAuthority(err)) {
    return next(notAuthorized());
  }
  if (status === undefined) {
    return next(err);
  }

  if (origin === 'assets') {
    return handleAssetBrowserActionFailure(err, {
      appName, workflowQueryService, req, res, next,
      pageDefaultsService,
      project, projectId, assetId, action, submittedFilename,
    });
  }

  if (status === 404) {
    return next(createNotFound());
  }

  let data;
  let primaryImageState;
  let assetTagEditor;
  try {
    data = await workflowQueryService.getProjectAssetViewer(projectId, assetId, req.body);
    if (data) {
      const viewerEligibility = await probePrimaryImageViewerEligibility(data, previewProbe);
      primaryImageState = buildPrimaryImageViewerState(
        data,
        await projectPrimaryImageService.getPrimaryImage(projectId),
        viewerEligibility,
      );
      assetTagEditor = await getAssetTagEditorData(req, data.asset);
    }
  } catch (renderErr) {
    return next(renderErr);
  }
  if (!data) {
    return next(createNotFound());
  }

  const overrides = {
    assetEditDialogOpen: true,
    formError: { message: describeAssetActionError(code, action) },
  };
  if (submittedFilename !== undefined) overrides.submittedFilename = submittedFilename;
  if (submittedDestinationCategory !== undefined) overrides.submittedDestinationCategory = submittedDestinationCategory;

  res.status(status).render('projects/asset-viewer.njk', {
    appName,
    ...await buildAssetViewerRenderModel(
      data,
      { ...primaryImageState, ...assetTagEditor, ...overrides },
      req,
      workflowQueryService,
      assetWorkflowMetadataService,
    ),
  });
}

async function handleAssetBrowserActionFailure(err, {
  appName, workflowQueryService, req, res, next,
  pageDefaultsService,
  project, projectId, assetId, action, submittedFilename,
}) {
  const code = err && err.code;
  const status = code ? ASSET_ACTION_ERROR_STATUS[code] : undefined;

  if (status === undefined) {
    return next(err);
  }
  if (status === 404) {
    return next(createNotFound());
  }

  let data;
  try {
    const presentation = resolveAssetBrowserPresentation(req.body, pageDefaultsService, { projectId });
    data = await buildAssetBrowserPageData(workflowQueryService, projectId, project, presentation);
    if (data) {
      data = {
        ...data,
        assets: await enrichProjectAssetsForRender(workflowQueryService, project, data, res.locals.clockFormat),
      };
    }
  } catch (renderErr) {
    return next(renderErr);
  }
  if (!data) {
    return next(createNotFound());
  }

  return res.status(status).render('projects/assets.njk', {
    appName,
    ...await buildBrowserRenderModel(project, data, pageDefaultsService, req, workflowQueryService, null, getProjectAssetsInheritedFilterDefaults(req.body)),
    query: {},
    error: null,
    archivedError: null,
    bulkNotice: null,
    moveNotice: null,
    assetActionNotice: null,
    renameFailure: {
      assetId,
      message: describeAssetActionError(code, action),
      submittedFilename: submittedFilename ?? '',
    },
  });
}
