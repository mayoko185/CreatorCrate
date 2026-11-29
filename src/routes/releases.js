import crypto from 'node:crypto';
import express from 'express';
import { getLocalTodayIso } from '../util/date.js';
import {
  AssetNotFoundError,
  createReleaseService,
  ReleaseArchivedError,
  ReleaseLinkConflictError,
  ReleaseParentArchivedError,
  ReleasePublishedError,
  ReleaseScheduleConflictError,
  ReleaseValidationError,
  ReleaseNotFoundError,
} from '../services/release-service.js';
import { RELEASE_ASSET_ROLES } from '../data/release-repository.js';
import { buildSocialContent } from '../services/social-content-builder.js';
import { buildReleaseSocialPrepPresentation } from '../services/release-social-prep-presenter.js';
import { isProjectArchived } from '../services/project-state.js';
import { presentProjectOptionCatalogue } from '../services/project-option-presenter.js';
import { ARCHIVED_PROJECT_STATUS } from '../data/project-repository.js';
import { isSafeRedirectTarget, parseCookies } from '../middleware/auth.js';
import {
  buildPageDefaultsDialogModel,
  handlePageDefaultsPost,
} from './page-defaults.js';
import {
  PAGE_DEFAULT_DEFINITIONS,
  PageDefaultsGenerationConflictError,
} from '../services/page-defaults-service.js';
import {
  buildCreateReleaseFormModel,
  getReleasePlatformChoices,
  getReleaseSignatureConfiguration,
  isNoSetReleaseDateSelected,
  normalizeSelectedAssetIds,
  omitLegacyStatusField,
  parseStrictInt,
  readSubmittedSocialPlatforms,
} from './release-create-form.js';
import { renderDashboardPage } from './dashboard-render.js';
import { extractCreationTicket, separateCreationTransport } from '../middleware/creation-operation-transport.js';
import { runCreationDelivery, sendCreationDisposition } from './creation-operations.js';
import {
  RELEASE_CREATE_OPERATION,
  RELEASE_CREATE_SCOPE,
  RELEASE_SELECTED_ASSETS_CREATE_OPERATION,
  releaseSelectedAssetsCreationScope,
} from '../services/release-creation-operations.js';

const SORT_OPTIONS = ['updated', 'created', 'planned', 'title'];
const PAGE_SIZE = 25;
const RELEASES_PAGE_DEFAULTS = 'releases';
const RELEASE_ASSET_DEFAULT_VIEW = 'grid';
const RELEASES_DEFAULT_LABELS = Object.freeze({
  fields: Object.freeze({
    sort: 'Sort',
    order: 'Order',
  }),
  options: Object.freeze({
    sort: Object.freeze({
      planned: 'Planned',
      updated: 'Updated',
      created: 'Created',
      title: 'Title',
    }),
    order: Object.freeze({ asc: 'Ascending', desc: 'Descending' }),
  }),
});
const RELEASES_NOTICES = Object.freeze({
  defaultsSaved: 'Releases defaults saved successfully.',
});
// WP12: the two saveable Releases settings (Sort by, Sort order), in the page
// definition's order. Search, Projects, Project Types, Schedule, Include
// archived, the exact-asset scope and the URL page size are temporary and
// never saved. Releases uses Global page defaults only.
const RELEASES_DEFAULT_FIELDS = Object.freeze(Object.keys(PAGE_DEFAULT_DEFINITIONS[RELEASES_PAGE_DEFAULTS]));
// WP12 mutation protocol (the reviewed WP9a F6/F7 contract, on the Releases
// page key): every Save / Reset defaults request carries the durable defaults
// generation it was prepared from and a client-chosen operation identity; the
// write is fenced inside its transaction and every JSON answer echoes the
// identity, so a late or duplicate request can never overwrite a newer write.
const RELEASES_DEFAULTS_GENERATION_FIELD = 'defaultsGeneration';
const RELEASES_DEFAULTS_OPERATION_FIELD = 'defaultsOperation';
const RELEASES_DEFAULTS_OPERATION_PATTERN = /^[A-Za-z0-9_-]{1,100}$/;
const RELEASES_DEFAULTS_CONFLICT_CODE = 'DEFAULTS_GENERATION_CONFLICT';
const RELEASES_DEFAULTS_CONFLICT_MESSAGE = 'Releases defaults changed since this page was loaded. '
  + 'No changes were made. Review the current defaults and try again.';
const RELEASES_DEFAULTS_RESET_MESSAGE = 'Releases defaults reset to the application defaults.';
// The temporary (never saved) Releases context a Reset defaults refresh keeps.
const RELEASES_TEMPORARY_REPEATED_KEYS = Object.freeze(['project', 'type']);
const SELECTED_ASSETS_RELEASE_CREATE_FLOW = 'selected-assets';
const SCHEDULE_REQUEST_FIELDS = Object.freeze(['plannedDate', 'plannedTime', 'expectedPlannedDate', 'expectedPlannedTime']);
// The user-editable New Release controls a dialog reopened after a successful
// create starts from. The schedule and Description are omitted: the client
// resets them to fresh browser-local defaults and the default signature.
const RELEASE_CREATE_RESET_VALUES = Object.freeze({
  projectId: '',
  title: '',
  notes: '',
  selectedPlatforms: Object.freeze([]),
  patreonUrl: '',
});

// ID-06.1 — the existing New Release JSON fields of a keyed delivery, merged
// into the shared creation body (status, code and creation stay the shared
// contract's). A result recovered later (status, Close, recovery) carries the
// same identity in `creation.result`.
function keyedReleaseCreationPresentation(disposition) {
  if (disposition.disposition === 'committed') {
    const result = disposition.result;
    if (result?.state === 'available') {
      const release = result.result;
      return {
        message: disposition.replayed === true
          ? `Release “${release.title}” was already created.`
          : `Release “${release.title}” created.`,
        release: { id: release.id, projectId: release.projectId, title: release.title, url: release.url },
        values: RELEASE_CREATE_RESET_VALUES,
      };
    }
    if (result?.state === 'deleted') return { message: 'This release was created, but it has since been deleted.' };
    return null;
  }
  if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
    return { message: disposition.fields.general || 'Fix the highlighted fields and try again.', errors: disposition.fields };
  }
  return null;
}

function assetCountLabel(assetIds) {
  const count = new Set(assetIds).size;
  return assetCountText(count);
}

function assetCountText(count) {
  return `${count} asset${count === 1 ? '' : 's'}`;
}

// ID-06.2 — the existing selected-assets New Release JSON fields of a keyed
// delivery (message, `release` with its Manage Release Assets location, and
// the host-project reset values), merged into the shared creation body. A
// refused selection reads as the legacy route words it.
function keyedSelectedAssetsReleaseCreationPresentation(disposition, projectService) {
  if (disposition.disposition === 'committed') {
    const result = disposition.result;
    if (result?.state === 'available') {
      const release = result.result;
      return {
        message: disposition.replayed === true
          ? `Release “${release.title}” was already created.`
          : `Release “${release.title}” created with ${assetCountText(release.assetCount)}.`,
        release: {
          id: release.id,
          projectId: release.projectId,
          title: release.title,
          url: release.url,
          manageAssetsUrl: release.manageAssetsUrl,
        },
        values: {
          ...RELEASE_CREATE_RESET_VALUES,
          projectId: String(release.projectId),
          title: projectService.findById(release.projectId)?.title ?? '',
        },
      };
    }
    if (result?.state === 'deleted') return { message: 'This release was created, but it has since been deleted.' };
    return null;
  }
  if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
    const errors = disposition.fields;
    const selectionError = errors.assetIds || errors.assets;
    return {
      message: errors.general
        || (selectionError && `${selectionError} Update the selection on Project Assets and try again.`)
        || 'Fix the highlighted fields and try again.',
      errors,
    };
  }
  return null;
}

function readSelectedAssetsReleaseReturnLocation(candidate, projectId) {
  if (!isSafeRedirectTarget(candidate)) return '';

  try {
    const url = new URL(candidate, 'http://creatorcrate.local');
    if (url.origin !== 'http://creatorcrate.local' || url.pathname !== `/projects/${projectId}/assets`) return '';
    return `${url.pathname}${url.search}${url.hash}`;
  } catch {
    return '';
  }
}

// The canonical Edit Release deep link (also generated by the Calendar and
// Dashboard Edit actions): Release Detail loads and opens its shared async
// Edit dialog for this release (release-edit-dialog.js).
function buildReleaseEditDeepLink(releaseId) {
  return `/releases/${releaseId}?edit=1`;
}

export { handleReleaseList, buildPageUrl };

/**
 * Raw URL-encoded Manage Assets Save bodies, keyed by request. Express's
 * extended parser (qs) compacts sparse indexed fields — `roles[1]=preview`
 * alone parses as `roles: ['preview']`, i.e. index 0 — so the parsed body can
 * no longer say which asset a role or order was submitted for. The existing
 * application parser retains the exact bytes it already read (same stream,
 * limits and CSRF chain) for this one route only, and the Save reads the
 * original field indices from them; see readReleaseAssetSaveFields.
 * @type {WeakMap<object, string>}
 */
const releaseAssetSaveRawBodies = new WeakMap();
const RELEASE_ASSET_SAVE_PATH = /^\/releases\/[^/]+\/assets\/?$/i;

/**
 * `verify` hook for the application's `express.urlencoded` parser: keeps the
 * raw body of a Manage Assets Save POST (already bounded by the parser's body
 * limit) and nothing for any other request.
 * @param {import('express').Request} req
 * @param {unknown} _res
 * @param {Buffer} buf
 * @param {string} [encoding]
 */
export function retainReleaseAssetSaveRawBody(req, _res, buf, encoding) {
  if (req.method === 'POST' && RELEASE_ASSET_SAVE_PATH.test(req.path)) {
    releaseAssetSaveRawBodies.set(req, buf.toString(encoding || 'utf8'));
  }
}

export function createReleasesRouter({
  appName, db, releaseService, projectService, workflowQueryService, creationOperationOrchestrator = null,
}) {
  const router = express.Router();
  // Pending one-time Manage Assets Save confirmations, owned by this router.
  const assetsSavedConfirmations = createReleaseAssetsSavedConfirmations();

  // ID-06.1 keyed standard Release creation: the shared orchestration and
  // receipt contract (release-creation-operations.js), with the existing
  // created-Release JSON fields added to the shared body so the New Release
  // dialogs present a keyed result exactly as before. The activity is
  // recorded here, after the delivery that itself committed (never on a
  // replay, status read, recovery or Close).
  function deliverStandardReleaseCreation(req, res) {
    const json = wantsJson(req);
    if (!creationOperationOrchestrator) {
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native: json ? null : {} });
    }
    return runCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: RELEASE_CREATE_OPERATION,
      scope: RELEASE_CREATE_SCOPE,
      input: separateCreationTransport(req.body || {}),
      native: json ? null : { fallbackLocation: '/releases' },
      presentation: keyedReleaseCreationPresentation,
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        releaseService.recordReleaseCreatedActivity(disposition.result.result);
      },
      // Not reached: this path runs only for a request that carries a key.
      legacy: () => sendCreationDisposition(req, res, { disposition: 'key-required' }, { native: json ? null : {} }),
    });
  }

  // ID-06.2 keyed selected-asset Release creation (the Project Assets dialog
  // and the Releases handoff dialog): scope `project:<submitted projectId>`,
  // which must be the scope the ticket was issued for. The activity carries
  // the attachment count of the Release this delivery created.
  function deliverSelectedAssetsReleaseCreation(req, res) {
    const json = wantsJson(req);
    if (!creationOperationOrchestrator) {
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native: json ? null : {} });
    }
    const projectId = parseStrictInt(req.body?.projectId);
    return runCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: RELEASE_SELECTED_ASSETS_CREATE_OPERATION,
      // An unreadable Project names no scope; the ticket then cannot verify.
      scope: projectId === null ? '' : releaseSelectedAssetsCreationScope(projectId),
      input: separateCreationTransport(req.body || {}),
      native: json ? null : { fallbackLocation: '/releases' },
      presentation: (disposition) => keyedSelectedAssetsReleaseCreationPresentation(disposition, projectService),
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        const release = disposition.result.result;
        releaseService.recordReleaseCreatedActivity(release, { assetCount: release.assetCount });
      },
      legacy: () => sendCreationDisposition(req, res, { disposition: 'key-required' }, { native: json ? null : {} }),
    });
  }

  // GET /releases — release-record list.
  router.get('/', (req, res, next) => {
    handleReleaseList(req, res, next, {
      appName,
      projectService,
      workflowQueryService,
    });
  });

  // WP12 read-only authority: the current saved-state metadata, for reopening
  // Filters & Defaults or reconciling an uncertain Save / Reset defaults
  // outcome. It never writes. A non-JSON request (a typed URL) opens Releases
  // with the dialog instead.
  router.get('/defaults', (req, res, next) => {
    if (!isEnhancedReleasesDefaultsRequest(req)) {
      res.redirect('/releases?defaults=1');
      return;
    }
    try {
      res.set('Cache-Control', 'no-store');
      res.json({
        status: 'success',
        authority: buildReleasesDefaultsAuthority(getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS)),
      });
    } catch (err) {
      next(err);
    }
  });

  // A stale or missing generation: nothing was written (the fence threw inside
  // the write transaction, which rolled back). JSON clients get a correlated
  // 409 with the current authority when it can be read; a native post
  // re-renders Releases with the conflict, never a success redirect.
  function respondReleasesDefaultsConflict(req, res, next, { kind, mutation, err, enhanced }) {
    if (enhanced) {
      let authority = null;
      try {
        authority = buildReleasesDefaultsAuthority(getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS));
      } catch {
        authority = null;
      }
      res.status(409).json({
        ...releasesDefaultsOperationAcknowledgement(kind, mutation, {
          result: 'conflict', generation: err.currentGeneration,
        }),
        status: 'error',
        code: RELEASES_DEFAULTS_CONFLICT_CODE,
        message: RELEASES_DEFAULTS_CONFLICT_MESSAGE,
        ...(authority && authority.generation === err.currentGeneration ? { authority } : {}),
      });
      return;
    }
    handleReleaseList(req, res, next, {
      appName,
      projectService,
      workflowQueryService,
      status: 409,
      defaultsDialogOpen: true,
      allowSavedDefaultsRedirect: false,
      notice: RELEASES_DEFAULTS_CONFLICT_MESSAGE,
      pagePath: '/',
      listQuery: readReleasesReturnQuery(req) ?? req.query,
    });
  }

  router.post('/defaults', (req, res, next) => {
    let nativeRedirectParams;
    try {
      resolveReleaseListAssetScope(req, req.query);
      if (!isEnhancedReleasesDefaultsRequest(req)) {
        // Native forms carry list context in the action query and return to page one.
        const filters = workflowQueryService.normalizeListFilters(req.query);
        nativeRedirectParams = toRepeatedSearchParams(buildReleaseManagementUrlQuery(filters, null, 1));
      }
    } catch (err) {
      return next(err);
    }
    const pageDefaultsService = getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS);
    const mutation = readReleasesDefaultsMutationRequest(req);
    handlePageDefaultsPost(req, res, next, {
      db,
      pageDefaultsService,
      page: RELEASES_PAGE_DEFAULTS,
      successMessage: RELEASES_NOTICES.defaultsSaved,
      saveErrorMessage: 'Releases defaults could not be saved. No changes were made.',
      validateSubmission: () => ({ generation: null }),
      // The generation fence runs inside the same transaction as the two
      // writes; a stale generation throws before anything is written, and any
      // later failure rolls the generation back with the writes. Only Sort and
      // Order are ever written (the page definition's allowlist).
      saveValidatedValues: ({ validatedValues, submission }) => {
        submission.generation = pageDefaultsService.advanceMutationGeneration(
          RELEASES_PAGE_DEFAULTS, mutation.expectedGeneration,
        );
        for (const option of RELEASES_DEFAULT_FIELDS) {
          pageDefaultsService.saveDefault(RELEASES_PAGE_DEFAULTS, option, validatedValues[option]);
        }
      },
      enhancedOperationPayload: ({ outcome, submission }) => releasesDefaultsOperationAcknowledgement('save', mutation, {
        result: outcome,
        generation: outcome === 'committed' ? submission?.generation ?? null : null,
      }),
      handleSaveError: ({ err, enhanced }) => {
        if (!(err instanceof PageDefaultsGenerationConflictError)) return false;
        respondReleasesDefaultsConflict(req, res, next, { kind: 'save', mutation, err, enhanced });
        return true;
      },
      // The JSON acknowledgement carries the post-commit authority so the
      // client updates the saved-state indicator without a second request.
      enhancedSuccessPayload: () => ({
        authority: buildReleasesDefaultsAuthority(getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS)),
      }),
      onValidationError: ({ submittedValues, errors }) => {
        handleReleaseList(req, res, next, {
          appName,
          projectService,
          workflowQueryService,
          status: 422,
          defaultsDialogOpen: true,
          defaultsSubmittedValues: submittedValues,
          defaultsErrors: errors,
          allowSavedDefaultsRedirect: false,
          notice: null,
          pagePath: '/',
        });
      },
      onSuccess: ({ validatedValues }) => {
        nativeRedirectParams.set('sort', validatedValues.sort);
        nativeRedirectParams.set('order', validatedValues.order);
        nativeRedirectParams.set('notice', 'releases_defaults_saved');
        res.redirect(`/releases?${nativeRedirectParams.toString()}`);
      },
    });
  });

  // WP12 Reset defaults: deletes only the allowlisted Releases keys (Sort and
  // Order, from PAGE_DEFAULT_DEFINITIONS, never the request). Every other
  // page's defaults and app settings stay. The refresh destination keeps the
  // temporary context of `returnTo` (exact asset, Search, Projects, Project
  // Types, Schedule, Include archived, page size) and lets Sort/Order resolve
  // to their application fallbacks, page 1.
  router.post('/defaults/reset', (req, res, next) => {
    const enhanced = isEnhancedReleasesDefaultsRequest(req);
    let pageDefaultsService;
    let refreshUrl;
    try {
      pageDefaultsService = getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS);
      refreshUrl = buildReleasesTemporaryContextUrl(readReleasesReturnQuery(req), workflowQueryService);
    } catch (err) {
      next(err);
      return;
    }
    const mutation = readReleasesDefaultsMutationRequest(req);

    let reset;
    let generation = null;
    try {
      // Fence and deletion in one transaction. A no-op Reset (no saved keys)
      // still advances the generation, so an older request prepared before it
      // is rejected as stale.
      reset = db.transaction(() => {
        generation = pageDefaultsService.advanceMutationGeneration(
          RELEASES_PAGE_DEFAULTS, mutation.expectedGeneration,
        );
        return pageDefaultsService.resetGlobalPageDefaults(RELEASES_PAGE_DEFAULTS);
      })();
    } catch (err) {
      if (err instanceof PageDefaultsGenerationConflictError) {
        respondReleasesDefaultsConflict(req, res, next, { kind: 'resetDefaults', mutation, err, enhanced });
        return;
      }
      if (enhanced) {
        res.status(500).json({
          ...releasesDefaultsOperationAcknowledgement('resetDefaults', mutation, { result: 'failed' }),
          status: 'error',
          message: 'Releases defaults could not be reset. No changes were made.',
        });
        return;
      }
      next(err);
      return;
    }

    if (!enhanced) {
      res.redirect(refreshUrl);
      return;
    }

    try {
      res.json({
        ...releasesDefaultsOperationAcknowledgement('resetDefaults', mutation, { result: 'committed', generation }),
        status: 'success',
        message: RELEASES_DEFAULTS_RESET_MESSAGE,
        reset,
        refreshUrl,
        authority: buildReleasesDefaultsAuthority(pageDefaultsService),
      });
    } catch {
      // The deletion committed; only the follow-up read failed. Say so rather
      // than claiming nothing changed, so the client never repeats it.
      res.status(500).json({
        ...releasesDefaultsOperationAcknowledgement('resetDefaults', mutation, { result: 'committed', generation }),
        status: 'error',
        committed: true,
        message: 'Releases defaults were reset, but the updated defaults could not be read. Reload the page.',
        reset,
        refreshUrl,
      });
    }
  });

  // GET /releases/calendar — Phase 2D: compatibility redirect. The
  // release-backed calendar lives at the canonical /calendar route (see
  // routes/calendar.js); this preserves the full query string (month and any
  // other parameters) exactly, so bookmarked/linked URLs keep working.
  router.get('/calendar', (req, res) => {
    const queryString = req.url.includes('?') ? req.url.slice(req.url.indexOf('?')) : '';
    res.redirect(`/calendar${queryString}`);
  });

  // GET /releases/new — Create form (requires project selection)
  router.get('/new', (req, res, next) => {
    try {
      const formModel = buildCreateReleaseFormModel({
        appName,
        projectService,
        values: req.query,
        errors: {},
      });
      formModel.releaseSignatureConfiguration = getReleaseSignatureConfiguration(req);
      formModel.platformChoices = getReleasePlatformChoices(req);
      if (formModel.projects.length === 0) {
        return res.status(422).render('releases/form.njk', {
          ...formModel,
          errors: { general: 'No active projects found. Create a project first.' },
          projects: [],
          selectedProjectId: null,
        });
      }

      res.render('releases/form.njk', formModel);
    } catch (err) {
      next(err);
    }
  });

  // POST /releases — Create a release
  router.post('/', (req, res, next) => {
    const body = req.body || {};
    const hasSelectedAssetIds = Object.hasOwn(body, 'selectedAssetIds');
    const hasReleaseCreateFlow = Object.hasOwn(body, 'releaseCreateFlow');
    const selectedAssetsFlow = body.releaseCreateFlow === SELECTED_ASSETS_RELEASE_CREATE_FLOW;
    const selectedAssetsIntent = selectedAssetsFlow || hasReleaseCreateFlow || hasSelectedAssetIds;

    if (req.query?.new === 'assets') {
      const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);

      try {
        if (!normalizedSelection.valid) {
          throw new ReleaseValidationError({ assetIds: 'Invalid asset selection format.' });
        }

        const assetIds = releaseService.validateAndNormalizeSelectedAssetIds(
          req.query.projectId,
          normalizedSelection.ids,
        );
        const projectId = parseStrictInt(req.query.projectId);
        const project = projectId === null ? null : projectService.findById(projectId);
        if (!project) {
          return next(createNotFound());
        }
        const selectedAssetsReturnTo = readSelectedAssetsReleaseReturnLocation(body.returnTo, projectId);
        const releaseCreateForm = buildCreateReleaseFormModel({
          appName,
          projectService,
          selectedAssetsFlow: true,
          selectedAssetsReturnTo,
          values: {
            projectId: String(projectId),
            title: project.title,
            selectedAssetIds: assetIds,
          },
          errors: {},
        });

        handleReleaseList(req, res, next, {
          appName,
          projectService,
          workflowQueryService,
          releaseCreateDialogOpen: true,
          releaseCreateForm,
          allowSavedDefaultsRedirect: false,
          notice: null,
          pagePath: '/',
        });
        return;
      } catch (err) {
        if (err instanceof ReleaseValidationError || err instanceof AssetNotFoundError) {
          const errors = err instanceof ReleaseValidationError
            ? { ...err.errors }
            : { assets: err.message };
          const selectedAssetError = errors.assetIds || errors.assets;
          if (selectedAssetError && !errors.general) {
            errors.general = selectedAssetError;
          }

          const projectId = parseStrictInt(req.query.projectId);
          const project = projectId === null ? null : projectService.findById(projectId);
          const selectedAssetsReturnTo = project
            ? readSelectedAssetsReleaseReturnLocation(body.returnTo, projectId)
            : '';
          const releaseCreateForm = buildCreateReleaseFormModel({
            appName,
            projectService,
            selectedAssetsFlow: true,
            selectedAssetsReturnTo,
            selectedAssetsInvalid: true,
            isFreshCreate: false,
            selectedAssetsRecoveryUrl: project ? (selectedAssetsReturnTo || `/projects/${project.id}/assets`) : null,
            values: {
              projectId: projectId === null ? '' : String(projectId),
              title: project?.title || '',
              selectedAssetIds: [],
            },
            errors,
          });

          handleReleaseList(req, res, next, {
            appName,
            projectService,
            workflowQueryService,
            status: 422,
            releaseCreateDialogOpen: true,
            releaseCreateForm,
            allowSavedDefaultsRedirect: false,
            notice: null,
            pagePath: '/',
          });
          return;
        }
        next(err);
        return;
      }
    }

    // ID-06.1: a keyed submission is a standard Release creation operation
    // (the Dashboard and Releases New Release dialogs and the standalone New
    // Release form); ID-06.2: a keyed submission of selected-asset shape (any
    // of releaseCreateFlow / selectedAssetIds) is a selected-asset Release
    // creation operation, whose canonicalization refuses any other flow. An
    // unkeyed one runs the existing code below unchanged; no key is
    // synthesized for it.
    if (extractCreationTicket(req).present) {
      return selectedAssetsIntent
        ? deliverSelectedAssetsReleaseCreation(req, res)
        : deliverStandardReleaseCreation(req, res);
    }

    // The New Release dialogs submit with Accept: application/json and stay on
    // their host page (the selected-assets flow from Project Assets included);
    // standalone form posts and the Releases handoff keep their redirect and
    // rerender.
    const json = (!selectedAssetsIntent || selectedAssetsFlow) && wantsJson(req);

    try {
      if ((hasReleaseCreateFlow && !selectedAssetsFlow) || (hasSelectedAssetIds && !selectedAssetsFlow)) {
        throw new ReleaseValidationError({ general: 'Invalid release creation flow.' });
      }

      const projectId = parseStrictInt(body.projectId);
      if (projectId === null) {
        throw new ReleaseValidationError({ projectId: 'Project is required.' });
      }

      const input = { ...parseReleaseInput(body), publishedDate: null };
      // "No set release date" wins over any stale date/time fields so the
      // service validation never rejects values the user opted out of.
      if (isNoSetReleaseDateSelected(body)) {
        input.plannedDate = null;
        input.plannedTime = null;
      }
      if (selectedAssetsFlow) {
        const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);
        if (!normalizedSelection.valid) {
          throw new ReleaseValidationError({ assetIds: 'Invalid asset selection format.' });
        }

        const release = releaseService.createReleaseWithSelectedAssets(
          projectId,
          input,
          normalizedSelection.ids,
        );
        if (json) {
          return res.status(201).json({
            status: 'success',
            message: `Release “${release.title}” created with ${assetCountLabel(normalizedSelection.ids)}.`,
            release: {
              id: release.id,
              projectId: release.project_id,
              title: release.title,
              url: `/releases/${release.id}`,
              manageAssetsUrl: `/releases/${release.id}/assets`,
            },
            // The project stays the host page's and the title its default.
            values: {
              ...RELEASE_CREATE_RESET_VALUES,
              projectId: String(release.project_id),
              title: projectService.findById(release.project_id)?.title ?? '',
            },
          });
        }
        return res.redirect(`/releases/${release.id}/assets`);
      }

      const release = releaseService.createRelease(projectId, input);
      if (json) {
        return res.status(201).json({
          status: 'success',
          message: `Release “${release.title}” created.`,
          release: { id: release.id, projectId: release.project_id, title: release.title, url: `/releases/${release.id}` },
          values: RELEASE_CREATE_RESET_VALUES,
        });
      }
      return res.redirect(`/releases/${release.id}`);
    } catch (err) {
      if (json) {
        const assetNotFound = selectedAssetsFlow && err instanceof AssetNotFoundError;
        const validation = assetNotFound || err instanceof ReleaseValidationError;
        const errors = err instanceof ReleaseValidationError ? { ...err.errors } : {};
        // A refused selection has no field of its own, so its reason is the message.
        const selectionError = assetNotFound ? err.message : (errors.assetIds || errors.assets);
        // The dialog keeps the whole draft, so no submitted values are echoed.
        return res.status(validation ? 422 : 500).json({
          status: 'error',
          code: validation ? 'VALIDATION_FAILED' : 'SERVER_ERROR',
          message: validation
            ? (errors.general
              || (selectionError && `${selectionError} Update the selection on Project Assets and try again.`)
              || 'Fix the highlighted fields and try again.')
            : 'Release creation failed. Please try again.',
          errors,
        });
      }
      if (err instanceof ReleaseValidationError || (selectedAssetsFlow && err instanceof AssetNotFoundError)) {
        const errors = err instanceof ReleaseValidationError
          ? { ...err.errors }
          : { assets: err.message };
        const selectedAssetError = errors.assetIds || errors.assets;
        if (selectedAssetsFlow && selectedAssetError && !errors.general) {
          errors.general = selectedAssetError;
        }

        let values = body;
        let selectedAssetsInvalid = false;
        let selectedAssetsRecoveryUrl = null;
        let selectedAssetsReturnTo = '';
        if (selectedAssetsIntent) {
          const normalizedSelection = normalizeSelectedAssetIds(body.selectedAssetIds);
          let selectedAssetIds = [];

          if (selectedAssetsFlow && normalizedSelection.valid && !selectedAssetError) {
            try {
              selectedAssetIds = releaseService.validateAndNormalizeSelectedAssetIds(
                body.projectId,
                normalizedSelection.ids,
              );
            } catch (selectionErr) {
              if (!(selectionErr instanceof ReleaseValidationError) && !(selectionErr instanceof AssetNotFoundError)) {
                throw selectionErr;
              }
              selectedAssetsInvalid = true;
            }
          } else {
            selectedAssetsInvalid = true;
          }

          const recoveryProjectId = parseStrictInt(body.projectId);
          const recoveryProject = recoveryProjectId === null ? null : projectService.findById(recoveryProjectId);
          selectedAssetsReturnTo = recoveryProject
            ? readSelectedAssetsReleaseReturnLocation(body.returnTo, recoveryProjectId)
            : '';
          selectedAssetsRecoveryUrl = recoveryProject
            ? (selectedAssetsReturnTo || `/projects/${recoveryProject.id}/assets`)
            : null;
          values = { ...body, selectedAssetIds };
        }

        renderReleaseCreateError(req, res, next, {
          appName,
          projectService,
          workflowQueryService,
          errors,
          values,
          selectedAssetsFlow: selectedAssetsIntent,
          selectedAssetsReturnTo,
          selectedAssetsInvalid,
          selectedAssetsRecoveryUrl,
        });
        return;
      }
      next(err);
    }
  });

  // GET /releases/:id — Release detail
  router.get('/:id', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    const release = releaseService.findRelease(id);
    if (!release) {
      return next(createNotFound());
    }

    const project = projectService.findById(release.project_id);
    const releaseAssets = releaseService.listReleaseAssets(id);
    const assetsSaved = consumeReleaseAssetsSavedConfirmation(req, res, id, assetsSavedConfirmations);

    res.render('releases/detail.njk', {
      ...buildReleaseDetailRenderModel({
        appName,
        releaseService,
        release,
        project,
        releaseAssets,
        req,
      }),
      assetsSavedNotice: assetsSaved ? RELEASE_ASSETS_SAVED_MESSAGE : null,
    });
  });

  // GET /releases/:id/edit — Edit form, or the editable release model for JSON clients
  router.get('/:id/edit', (req, res, next) => {
    const json = wantsJson(req);
    if (json) {
      // The same URL serves HTML redirects and JSON models.
      res.vary('Accept');
      res.set('Cache-Control', 'no-store');
    }
    const id = parseId(req.params.id);
    if (id === null) {
      return json ? sendReleaseNotFoundJson(res) : next(createNotFound());
    }

    const release = releaseService.findRelease(id);
    if (!release) {
      return json ? sendReleaseNotFoundJson(res) : next(createNotFound());
    }

    // Archived releases and releases in archived projects are read-only.
    // Redirect to detail view instead of showing the edit form.
    const project = projectService.findById(release.project_id);
    if (release.archived_at || isProjectArchived(project)) {
      if (json) {
        const releaseArchived = Boolean(release.archived_at);
        return sendReleaseEditJsonError(res, 409, releaseArchived ? 'RELEASE_ARCHIVED' : 'PROJECT_ARCHIVED',
          releaseArchived
            ? 'Archived releases are read-only.'
            : 'Releases in archived projects are read-only.');
      }
      return res.redirect(`/releases/${id}`);
    }

    if (json) {
      return res.json({ status: 'success', ...buildReleaseEditModel(req, release, project) });
    }

    // Compatibility for bookmarked and external /edit links. Editing stays on
    // Release Detail, so a legacy returnTo is not carried along.
    return res.redirect(buildReleaseEditDeepLink(id));
  });

  // POST /releases/:id — Update a release. Only the shared async Edit Release
  // dialog edits releases: it submits the complete form with
  // Accept: application/json and receives the authoritative edit model. Every
  // save names the Release link the form loaded (expectedPatreonUrl); a save
  // without it, or one whose link is no longer stored, changes nothing.
  router.post('/:id', (req, res, next) => {
    if (!wantsJson(req)) {
      return next(createReleaseEditNotAcceptable());
    }
    const id = parseId(req.params.id);
    if (id === null) {
      return sendReleaseNotFoundJson(res);
    }

    try {
      const input = parseReleaseInput(req.body);
      const release = releaseService.updateRelease(id, input);
      if (!release) {
        return sendReleaseNotFoundJson(res);
      }
      return res.json({
        status: 'success',
        message: 'Release updated.',
        ...buildReleaseEditModel(req, release, projectService.findById(release.project_id)),
      });
    } catch (err) {
      return sendReleaseUpdateJsonError(req, res, id, err);
    }
  });

  // GET /releases/:id/publish — Open the detail-hosted publication dialog.
  router.get('/:id/publish', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    const release = releaseService.findRelease(id);
    if (!release) {
      return wantsJson(req) ? sendReleaseNotFoundJson(res) : next(createNotFound());
    }

    const project = projectService.findById(release.project_id);

    if (wantsJson(req)) {
      return sendReleasePublishModelJson(req, res, next, { appName, releaseService, release, project });
    }

    // Archived and already-published releases cannot enter publication review.
    if (release.archived_at || isProjectArchived(project)) {
      return res.redirect(`/releases/${id}`);
    }
    if (release.published_date != null) {
      return res.redirect(`/releases/${id}`);
    }

    return res.redirect(`/releases/${id}?publish=1`);
  });

  // POST /releases/:id/publish — Publish a release. The Review & Publish dialog
  // asks for JSON and stays on its page; a plain form post keeps its redirect.
  router.post('/:id/publish', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return wantsJson(req) ? sendReleaseNotFoundJson(res) : next(createNotFound());
    }

    // Resolve the published date from: explicit form value, then the release's
    // previously edited date, then null (service falls back to today).
    const submittedDate = parsePublishedDateInput(req.body.publishedDate);
    const existingRelease = releaseService.findRelease(id);
    if (!existingRelease) {
      return wantsJson(req) ? sendReleaseNotFoundJson(res) : next(createNotFound());
    }
    const publishedDate = submittedDate || existingRelease.published_date || null;
    const submittedProjectStatus = req.body.projectStatus ?? '';

    try {
      const published = releaseService.publishRelease(id, publishedDate, { projectStatus: submittedProjectStatus });
      // Nothing after this point may report the committed publication as failed.
      const socialPreparationAvailable = initializeSocialPreparationAfterPublication(req, id);

      if (wantsJson(req)) {
        return res.json({
          status: 'success',
          message: 'Release published.',
          ...buildReleasePublishModel(published, projectService.findById(published.project_id)),
          socialPreparation: { available: socialPreparationAvailable },
          values: { publishedDate: published.published_date, projectStatus: '' },
        });
      }
      res.redirect(`/releases/${id}${socialPreparationAvailable ? '?prep=1' : ''}`);
    } catch (err) {
      if (wantsJson(req)) {
        return sendReleasePublishJsonError(req, res, id, err, { releaseService, projectService });
      }
      if (err instanceof ReleaseNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError) {
        const release = releaseService.findRelease(id);
        if (!release) {
          return next(createNotFound());
        }
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        // Resolve prefill date: submitted value (even if invalid), then persisted, then today
        const today = getLocalTodayIso();
        const prefillDate = submittedDate || release.published_date || today;

        const errors = err.errors || { general: err.message };
        if (release.published_date != null) {
          res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
            appName,
            releaseService,
            release,
            project,
            releaseAssets,
            req,
            errors,
          }));
          return;
        }

        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          publishDialogOpen: true,
          publishDialogForm: {
            prefillDate,
            projectStatus: submittedProjectStatus,
            errors,
          },
        }));
        return;
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        const release = releaseService.findRelease(id);
        if (!release) {
          return next(createNotFound());
        }
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          errors: { general: err.message },
        }));
        return;
      }
      next(err);
    }
  });

  // POST /releases/:id/archive — Archive a release
  router.post('/:id/archive', (req, res, next) => {
    const id = parseId(req.params.id);
    // The Edit Release dialog archives in place (Accept: application/json);
    // any other request keeps the native redirect and error pages below.
    if (wantsJson(req)) {
      return handleReleaseArchiveJson(res, releaseService, projectService, id);
    }
    if (id === null) {
      return next(createNotFound());
    }

    try {
      releaseService.archiveRelease(id);
      res.redirect(`/releases/${id}`);
    } catch (err) {
      if (err instanceof ReleaseNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError) {
        const release = releaseService.findRelease(id);
        if (!release) {
          return next(createNotFound());
        }
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          errors: err.errors,
        }));
        return;
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        const release = releaseService.findRelease(id);
        if (!release) {
          return next(createNotFound());
        }
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          errors: { general: err.message },
        }));
        return;
      }
      next(err);
    }
  });

  // POST /releases/:id/schedule — JSON-only date-only quick schedule / Undo.
  // Fields are forwarded only when present so the service can tell an omitted
  // expected schedule from an intentional null.
  router.post('/:id/schedule', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return res.status(404).json({ status: 'error', code: 'RELEASE_NOT_FOUND', message: 'Release not found.' });
    }

    const body = req.body !== null && typeof req.body === 'object' ? req.body : {};
    const input = {};
    for (const field of SCHEDULE_REQUEST_FIELDS) {
      if (Object.hasOwn(body, field)) input[field] = body[field];
    }

    try {
      const result = releaseService.scheduleRelease(id, input);
      const { plannedDate } = result.schedule;
      let message = 'Release schedule unchanged.';
      if (result.changed) message = plannedDate ? `Release scheduled for ${plannedDate}.` : 'Release schedule cleared.';
      res.json({
        status: 'success',
        message,
        changed: result.changed,
        release: {
          id: result.release.id,
          previousSchedule: result.previousSchedule,
          schedule: result.schedule,
        },
      });
    } catch (err) {
      if (err instanceof ReleaseNotFoundError) {
        return res.status(404).json({ status: 'error', code: 'RELEASE_NOT_FOUND', message: 'Release not found.' });
      }
      if (err instanceof ReleaseScheduleConflictError) {
        return res.status(409).json({
          status: 'error',
          code: err.code,
          message: 'This release was changed elsewhere. Reload to see its current schedule.',
          currentSchedule: err.currentSchedule,
        });
      }
      if (err instanceof ReleaseValidationError) {
        const errors = err.errors || {};
        return res.status(422).json({
          status: 'error',
          code: 'VALIDATION_FAILED',
          message: Object.values(errors)[0] || 'Release schedule is invalid.',
          errors,
        });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return res.status(422).json({
          status: 'error',
          code: err instanceof ReleaseArchivedError ? 'RELEASE_ARCHIVED' : 'PROJECT_ARCHIVED',
          message: err.message,
          errors: { general: err.message },
        });
      }
      next(err);
    }
  });

  // POST /releases/:id/delete — Permanently delete a release
  router.post('/:id/delete', (req, res, next) => {
    const id = parseId(req.params.id);
    // The Edit Release dialog deletes in place (Accept: application/json);
    // any other request keeps the native redirect and error pages below.
    if (wantsJson(req)) {
      return handleReleaseDeleteJson(res, releaseService, projectService, id);
    }
    if (id === null) {
      return next(createNotFound());
    }

    try {
      releaseService.deleteRelease(id);
      res.redirect('/releases');
    } catch (err) {
      if (err instanceof ReleaseNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        const existing = releaseService.findRelease(id);
        if (!existing) {
          return next(createNotFound());
        }
        const project = projectService.findById(existing.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release: existing,
          project,
          releaseAssets,
          req,
          errors: { general: err.message },
        }));
        return;
      }
      next(err);
    }
  });

  // GET /releases/:id/assets — Asset management page (Phase 9-1)
  router.get('/:id/assets', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    let viewModel;
    try {
      // The page service is the single authority for loading and validating
      // both the release and its parent project.
      viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
    } catch (err) {
      if (err instanceof ReleaseNotFoundError) {
        return next(createNotFound());
      }
      throw err;
    }

    res.render('releases/assets.njk', {
      appName,
      ...buildAssetPageRenderModel(id, req, viewModel),
      roles: RELEASE_ASSET_ROLES,
    });
  });

  // POST /releases/:id/assets — Save asset selection
  router.post('/:id/assets', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    const release = releaseService.findRelease(id);
    if (!release) {
      return next(createNotFound());
    }

    // The Save form posts application/x-www-form-urlencoded, the only body
    // whose draft this route can read. Any other media type (JSON, which the
    // application parser also accepts; text/plain, octet-stream, multipart or
    // none, which leave req.body empty) is refused before the draft is read,
    // so an uninterpreted body is never a full or partial membership
    // replacement. CSRF has already run.
    if (!isReleaseAssetSaveFormRequest(req)) {
      return next(createUnsupportedReleaseAssetSaveMediaType());
    }

    try {
      // The unified picker submits only selectedAssetIds[]. Keep accepting the
      // legacy role/order fields for compatibility with older clients and
      // direct integrations, but do not make membership depend on them. See
      // readReleaseAssetSaveDraft for the accepted payload shapes.
      const draft = readReleaseAssetSaveDraft(req.body, readReleaseAssetSaveFields(req));

      // Reject malformed input shapes — never treat them as an intentional clear.
      if (!draft.valid) {
        throw new ReleaseValidationError({
          general: draft.invalidOrder ? RELEASE_ASSET_INVALID_ORDER_MESSAGE : 'Invalid asset selection format.',
        });
      }
      if (draft.entries.some((entry) => entry.assetId === null)) {
        throw new ReleaseValidationError({ general: 'Invalid asset selection.' });
      }

      const { membershipOnly } = draft;
      const selections = draft.entries.map(({ assetId, role, sortOrder }) => (
        membershipOnly ? { assetId } : { assetId, role, sortOrder }
      ));

      releaseService.selectAssets(id, selections, { membershipOnly });
      // Only a completed Save reaches here, so only it is issued a ticket.
      res.redirect(buildReleaseAssetsSavedLocation(id, assetsSavedConfirmations.issue(id)));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError) {
        // Render the SUBMITTED selections so the user does not lose input.
        // Do NOT render persisted releaseAssets as the draft — that would
        // clobber the user's changes after a validation failure. The service
        // keeps submitted and persisted membership separate and hydrates
        // off-page submitted IDs with one batched project-scoped lookup.
        const submitted = buildSubmittedReleaseAssets(req);
        const viewModel = releaseService.getReleaseAssetSaveErrorPage(
          id,
          req.query,
          submitted.assets,
          res.locals.clockFormat,
        );
        const errors = err.errors || { general: err.message };
        // A malformed draft is refused here before selectAssets reaches its
        // read-only guards. A read-only page (server-side release / parent
        // project state, never request data) has no draft to recover: it
        // keeps displaying the complete persisted saved collection with the
        // refusal, and renders no retry carrier.
        if (viewModel.readOnly) {
          res.status(422).render('releases/assets.njk', {
            appName,
            ...buildAssetPageRenderModel(id, req, viewModel, { errors }),
            roles: RELEASE_ASSET_ROLES,
            selectionErrorMessages: describeReleaseAssetSelectionErrors(errors, []),
          });
          return;
        }
        // An editable page whose submitted draft cannot be reconstructed
        // fails closed: the refusal shows the saved collection with no Save
        // form and no selection or role controls, so the lost draft can never
        // be resubmitted as an apparently intentional empty selection, and an
        // explicit role/order submission is never silently replaced by the
        // persisted values. Reloading Manage Assets starts a fresh edit.
        if (!submitted.recoverable) {
          res.status(422).render('releases/assets.njk', {
            appName,
            ...buildAssetPageRenderModel(id, req, viewModel, { errors }),
            roles: RELEASE_ASSET_ROLES,
            saveRecoveryUnavailable: true,
            selectionErrorMessages: describeReleaseAssetSelectionErrors(errors, []),
          });
          return;
        }
        res.status(422).render('releases/assets.njk', {
          appName,
          ...buildAssetPageRenderModel(id, req, viewModel, {
            releaseAssets: viewModel.submittedReleaseAssets,
            assetPresentation: viewModel.submittedAssetPresentation,
            errors,
          }),
          roles: RELEASE_ASSET_ROLES,
          // A rejected legacy (role/order) draft keeps its explicit per-asset
          // role and order in the retry form; a membership-only draft does not
          // gain them, so its retry stays membership-only.
          // One compact `roleOrder` field keeps a large draft resubmittable
          // within the URL-encoded parameter limit.
          submittedRoleOrder: submitted.legacy && submitted.assets.length
            ? serializeCompactRoleOrder(submitted.assets)
            : '',
          selectionErrorMessages: describeReleaseAssetSelectionErrors(errors, submitted.assets),
        });
        return;
      }
      if (err instanceof ReleasePublishedError) {
        const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
        res.status(422).render('releases/assets.njk', {
          appName,
          ...buildAssetPageRenderModel(id, req, viewModel, {
            errors: { general: err.message },
          }),
          roles: RELEASE_ASSET_ROLES,
        });
        return;
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
        res.status(422).render('releases/assets.njk', {
          appName,
          ...buildAssetPageRenderModel(id, req, viewModel, {
            errors: { general: err.message },
          }),
          roles: RELEASE_ASSET_ROLES,
        });
        return;
      }
      next(err);
    }
  });

  // POST /releases/:id/assets/:assetId/remove — Remove a single selected asset from a release
  // This is a corrective mutation for missing selected assets.
  // Only selected assets that are currently missing can be removed through this route.
  router.post('/:id/assets/:assetId/remove', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    const assetId = parseId(req.params.assetId);
    if (assetId === null) {
      return next(createNotFound());
    }

    const release = releaseService.findRelease(id);
    if (!release) {
      return next(createNotFound());
    }

    try {
      releaseService.removeAssetFromRelease(id, assetId);
      res.redirect(`/releases/${id}`);
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          errors: { general: err.message },
        }));
        return;
      }
      if (err instanceof ReleasePublishedError || err instanceof ReleaseValidationError) {
        const project = projectService.findById(release.project_id);
        const releaseAssets = releaseService.listReleaseAssets(id);
        res.status(422).render('releases/detail.njk', buildReleaseDetailRenderModel({
          appName,
          releaseService,
          release,
          project,
          releaseAssets,
          req,
          errors: err.errors || { general: err.message },
        }));
        return;
      }
      next(err);
    }
  });

  // ─── Phase 9-2: Explicit Release Asset Curation Mutations ─────────────
  //
  // Every POST describes one deliberate mutation and must not affect
  // selections hidden by filtering or pagination. All routes use
  // POST/redirect/GET after successful mutations.
  //
  // Routes do NOT import repositories — all lifecycle and ownership
  // decisions are in the service layer.

  // POST /releases/:id/assets/add — Add one candidate asset
  router.post('/:id/assets/add', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) return next(createNotFound());

    const assetId = parseStrictInt(req.body.assetId);
    if (assetId === null) {
      return renderAssetPageWithError(req, res, id, { general: 'Invalid asset ID.' }, { releaseService, appName });
    }

    try {
      releaseService.addCandidateAsset(id, assetId);
      const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
      res.redirect(buildAssetRedirectUrl(id, viewModel, req.query));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError || err instanceof ReleasePublishedError) {
        return renderAssetPageWithError(req, res, id, err.errors || { general: err.message }, { releaseService, appName });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return renderAssetPageWithError(req, res, id, { general: err.message }, { releaseService, appName });
      }
      next(err);
    }
  });

  // POST /releases/:id/assets/:assetId/remove-selected — Remove one selected mutable asset
  router.post('/:id/assets/:assetId/remove-selected', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) return next(createNotFound());

    const assetId = parseId(req.params.assetId);
    if (assetId === null) return next(createNotFound());

    try {
      releaseService.removeSelectedAsset(id, assetId);
      const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
      res.redirect(buildAssetRedirectUrl(id, viewModel, req.query));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError || err instanceof ReleasePublishedError) {
        return renderAssetPageWithError(req, res, id, err.errors || { general: err.message }, { releaseService, appName });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return renderAssetPageWithError(req, res, id, { general: err.message }, { releaseService, appName });
      }
      next(err);
    }
  });

  // POST /releases/:id/assets/:assetId/role — Change one selected asset's role
  router.post('/:id/assets/:assetId/role', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) return next(createNotFound());

    const assetId = parseId(req.params.assetId);
    if (assetId === null) return next(createNotFound());

    const role = typeof req.body.role === 'string' ? req.body.role.trim().toLowerCase() : '';

    try {
      releaseService.updateAssetRole(id, assetId, role);
      const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
      res.redirect(buildAssetRedirectUrl(id, viewModel, req.query));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError || err instanceof ReleasePublishedError) {
        return renderAssetPageWithError(req, res, id, err.errors || { general: err.message }, { releaseService, appName });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return renderAssetPageWithError(req, res, id, { general: err.message }, { releaseService, appName });
      }
      next(err);
    }
  });

  // POST /releases/:id/assets/:assetId/move-up — Move one selected asset up
  router.post('/:id/assets/:assetId/move-up', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) return next(createNotFound());

    const assetId = parseId(req.params.assetId);
    if (assetId === null) return next(createNotFound());

    try {
      releaseService.moveAssetUp(id, assetId);
      const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
      res.redirect(buildAssetRedirectUrl(id, viewModel, req.query));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError || err instanceof ReleasePublishedError) {
        return renderAssetPageWithError(req, res, id, err.errors || { general: err.message }, { releaseService, appName });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return renderAssetPageWithError(req, res, id, { general: err.message }, { releaseService, appName });
      }
      next(err);
    }
  });

  // POST /releases/:id/assets/:assetId/move-down — Move one selected asset down
  router.post('/:id/assets/:assetId/move-down', (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) return next(createNotFound());

    const assetId = parseId(req.params.assetId);
    if (assetId === null) return next(createNotFound());

    try {
      releaseService.moveAssetDown(id, assetId);
      const viewModel = releaseService.getReleaseAssetManagementPage(id, req.query, res.locals.clockFormat);
      res.redirect(buildAssetRedirectUrl(id, viewModel, req.query));
    } catch (err) {
      if (err instanceof ReleaseNotFoundError || err instanceof AssetNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof ReleaseValidationError || err instanceof ReleasePublishedError) {
        return renderAssetPageWithError(req, res, id, err.errors || { general: err.message }, { releaseService, appName });
      }
      if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
        return renderAssetPageWithError(req, res, id, { general: err.message }, { releaseService, appName });
      }
      next(err);
    }
  });

  return router;
}

function releaseListQueryFromSearchParams(searchParams) {
  const query = {};
  for (const [key, value] of searchParams) {
    if (!Object.hasOwn(query, key)) {
      query[key] = value;
    } else if (Array.isArray(query[key])) {
      query[key].push(value);
    } else {
      query[key] = [query[key], value];
    }
  }
  return query;
}

// Only the exact Dashboard path or a canonical /releases list location can
// host a create-validation rerender; anything else falls back to the
// standalone form.
function readReleaseCreateDialogContext(body) {
  const candidate = body?.returnTo;
  if (candidate === '/') return { host: '/', invocationReturnTo: '', listQuery: null };
  if (!isSafeRedirectTarget(candidate)) return null;

  try {
    const url = new URL(candidate, 'http://creatorcrate.local');
    if (url.origin !== 'http://creatorcrate.local' || url.pathname !== '/releases') return null;
    return {
      host: '/releases',
      invocationReturnTo: `${url.pathname}${url.search}${url.hash}`,
      listQuery: releaseListQueryFromSearchParams(url.searchParams),
    };
  } catch {
    return null;
  }
}

function renderReleaseCreateError(req, res, next, {
  appName,
  projectService,
  workflowQueryService,
  errors,
  values = req.body,
  selectedAssetsFlow = false,
  selectedAssetsReturnTo = '',
  selectedAssetsInvalid = false,
  selectedAssetsRecoveryUrl = null,
}) {
  const createDialogContext = selectedAssetsFlow ? null : readReleaseCreateDialogContext(req.body);
  const releaseCreateForm = buildCreateReleaseFormModel({
    appName,
    projectService,
    values,
    errors,
    selectedAssetsFlow,
    selectedAssetsReturnTo,
    selectedAssetsInvalid,
    selectedAssetsRecoveryUrl,
    isFreshCreate: false,
    invocationReturnTo: createDialogContext?.invocationReturnTo || '',
  });

  if (createDialogContext?.host === '/') {
    renderDashboardPage(req, res, next, {
      appName,
      workflowQueryService,
      projectService,
      status: 422,
      releaseCreateDialogOpen: true,
      releaseCreateForm,
    });
    return;
  }

  if (selectedAssetsFlow || createDialogContext) {
    handleReleaseList(req, res, next, {
      appName,
      projectService,
      workflowQueryService,
      status: 422,
      releaseCreateDialogOpen: true,
      releaseCreateForm,
      allowSavedDefaultsRedirect: false,
      notice: null,
      pagePath: '/',
      listQuery: createDialogContext?.listQuery || req.query,
    });
    return;
  }

  res.status(422).render('releases/form.njk', {
    ...releaseCreateForm,
    releaseSignatureConfiguration: getReleaseSignatureConfiguration(req),
    platformChoices: getReleasePlatformChoices(req),
  });
}

/**
 * GET /releases list handler.
 * @param {import('express').Request} req
 * @param {import('express').Response} res
 * @param {import('express').NextFunction} next
 * @param {object} deps - { appName, projectService, workflowQueryService }
 */
function handleReleaseList(
  req,
  res,
  next,
  {
    appName,
    projectService,
    workflowQueryService,
    status = 200,
    releaseCreateDialogOpen = false,
    releaseCreateForm = null,
    defaultsDialogOpen = req.query?.defaults === '1',
    defaultsSubmittedValues = null,
    defaultsErrors = {},
    allowSavedDefaultsRedirect = req.query?.defaults !== '1',
    notice = resolveReleasesNotice(req.query?.notice),
    pagePath = req.path,
    listQuery = req.query,
  },
) {
  try {
    const pageDefaultsService = getReleasePageDefaultsService(req, RELEASES_PAGE_DEFAULTS);
    const rawQuery = listQuery && typeof listQuery === 'object' ? listQuery : {};
    const normalizedRawQuery = omitLegacyStatusField(rawQuery);
    const assetScope = resolveReleaseListAssetScope(req, normalizedRawQuery, projectService);
    const presentation = resolveReleasePresentation(normalizedRawQuery, pageDefaultsService, RELEASES_PAGE_DEFAULTS);
    const effectiveQuery = {
      ...normalizedRawQuery,
      sort: presentation.sort,
      order: presentation.order,
    };
    const normalizedFilters = workflowQueryService.normalizeListFilters(effectiveQuery);
    const projectOptions = workflowQueryService.getProjectsPageFilterOptions(normalizedFilters.projectIds);
    const basePath = req.baseUrl;
    const pageUrlRequest = pagePath === req.path ? req : { baseUrl: req.baseUrl, path: pagePath };

    // Release lists always use the list presentation; legacy view query values
    // are intentionally ignored so existing board URLs remain safe.
    const { releases, total, page, pageSize, pageCount, today, hasAnyReleases } = workflowQueryService.getReleaseList(
      effectiveQuery,
      { normalizedFilters },
    );
    const urlQuery = buildReleaseManagementUrlQuery(normalizedFilters, presentation, page);
    if (allowSavedDefaultsRedirect && shouldRedirectToSavedReleaseManagementDefaults(
      normalizedRawQuery,
      presentation,
      { preserveDefaultsDialog: true },
    )) {
      return res.redirect(buildPageUrl(pageUrlRequest, urlQuery)({}));
    }
    const pageUrl = buildPageUrl(pageUrlRequest, urlQuery);
    const query = buildReleaseManagementRenderQuery(normalizedFilters, presentation, page);
    const clearUrl = buildPageUrl(
      pageUrlRequest,
      buildReleaseManagementUrlQuery(
        normalizedFilters,
        presentation,
        page,
      ),
    )(buildReleaseManagementClearOverrides());
    // WP12: the authority JSON of this rendered page (saved-key presence,
    // durable generation, the effective Sort/Order this page shows). A read
    // failure fails closed: the dialog cannot save without it.
    let releasesDefaultsAuthority = null;
    try {
      releasesDefaultsAuthority = buildReleasesDefaultsAuthority(pageDefaultsService, {
        current: { sort: presentation.sort, order: presentation.order },
        currentUrl: pageUrl({}),
        resetFiltersUrl: clearUrl,
      });
    } catch {
      releasesDefaultsAuthority = null;
    }
    const projectFilter = buildReleasesProjectFilterModel(projectOptions, normalizedFilters.projectIds);

    res.status(status).render('releases/index.njk', {
      appName,
      releases,
      total,
      page,
      pageSize,
      pageCount,
      today,
      hasAnyReleases,
      pageUrl,
      clearUrl,
      query,
      projectOptions,
      projectFilterOptions: projectFilter.options,
      projectFilterSelectedValues: projectFilter.selectedValues,
      projectTypeOptions: buildReleasesProjectTypeOptions(req, normalizedFilters.projectTypes),
      selectedProjectId: normalizedFilters.projectId,
      assetScope,
      releasesDefaultsAuthority,
      releasesDefaultsAuthorityJson: releasesDefaultsAuthority
        ? serializeReleasesAuthorityJson(releasesDefaultsAuthority)
        : '',
      sortOptions: SORT_OPTIONS,
      basePath,
      releasesLiveFiltering: true,
      releaseCreateDialogOpen: Boolean(releaseCreateDialogOpen),
      releaseSignatureConfiguration: getReleaseSignatureConfiguration(req),
      platformChoices: getReleasePlatformChoices(req),
      releaseCreateForm: releaseCreateForm || buildCreateReleaseFormModel({
        appName,
        projectService,
      }),
      ...buildReleasesRenderExtras({
        pageDefaultsService,
        defaultsDialogOpen,
        defaultsSubmittedValues,
        defaultsErrors,
        notice,
      }),
    });
  } catch (err) {
    next(err);
  }
}

function resolveReleasesNotice(code) {
  return code === 'releases_defaults_saved' ? RELEASES_NOTICES.defaultsSaved : null;
}

function isEnhancedReleasesDefaultsRequest(req) {
  return String(req.get?.('Accept') || '').toLowerCase().includes('application/json');
}

function readReleasesDefaultsMutationRequest(req) {
  const body = req.body && typeof req.body === 'object' ? req.body : {};
  const generation = body[RELEASES_DEFAULTS_GENERATION_FIELD];
  const operation = body[RELEASES_DEFAULTS_OPERATION_FIELD];
  const parsedGeneration = typeof generation === 'string' && /^(0|[1-9]\d*)$/.test(generation)
    ? Number(generation)
    : Number.NaN;
  return {
    // Missing or malformed: null, which never matches the stored generation.
    expectedGeneration: Number.isSafeInteger(parsedGeneration) ? parsedGeneration : null,
    operationId: typeof operation === 'string' && RELEASES_DEFAULTS_OPERATION_PATTERN.test(operation)
      ? operation
      : null,
  };
}

// The request-correlated acknowledgement. `generation` is the stored
// generation this answer establishes: the new one after a commit, the current
// one on a conflict, and null when the handler made no claim about it.
function releasesDefaultsOperationAcknowledgement(kind, mutation, { result, generation = null }) {
  return {
    operation: {
      id: mutation.operationId,
      kind,
      result,
      committed: result === 'committed',
      expectedGeneration: mutation.expectedGeneration,
      generation,
    },
  };
}

// The Releases list location a defaults mutation was made from (`returnTo`),
// as a raw query object; null unless it is a same-origin /releases address.
function readReleasesReturnQuery(req) {
  const candidate = req.body?.returnTo;
  if (typeof candidate !== 'string' || !isSafeRedirectTarget(candidate)) return null;
  try {
    const url = new URL(candidate, 'http://creatorcrate.local');
    if (url.origin !== 'http://creatorcrate.local' || url.pathname !== '/releases') return null;
    return releaseListQueryFromSearchParams(url.searchParams);
  } catch {
    return null;
  }
}

/**
 * The Reset defaults refresh destination: the temporary (never saved) context
 * of `rawQuery` in canonical form — the exact-asset scope exactly as supplied
 * (validated by the GET itself, so an invalid scope is never widened into an
 * unrestricted listing), Search, repeated Projects and Project Types,
 * Schedule, Include archived and the URL page size. Sort/Order are left to
 * resolve from the (now deleted) defaults, page 1.
 */
function buildReleasesTemporaryContextUrl(rawQuery, workflowQueryService) {
  const source = rawQuery && typeof rawQuery === 'object' ? rawQuery : {};
  const temporary = {};
  for (const key of ['search', ...RELEASES_TEMPORARY_REPEATED_KEYS, 'schedule', 'includeArchived', 'pageSize']) {
    if (Object.hasOwn(source, key)) temporary[key] = source[key];
  }
  const query = {};
  if (Object.hasOwn(source, 'asset')) {
    query.asset = Array.isArray(source.asset) ? source.asset.map(String) : String(source.asset ?? '');
  }
  Object.assign(query, buildReleaseManagementUrlQuery(workflowQueryService.normalizeListFilters(temporary), null, 1));
  const search = toRepeatedSearchParams(query).toString();
  return search ? `/releases?${search}` : '/releases';
}

function fingerprintReleasesDefaults(text) {
  // FNV-1a (32-bit): a compact revision token, not a security boundary.
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, '0');
}

/**
 * WP12 authoritative Releases defaults metadata. Saved status is stored key
 * presence (describeSavedDefaults), never a comparison with the fallback, so
 * an explicitly saved fallback-equal value still reports saved. Releases
 * defaults are Global only: there is no Project scope here.
 */
function buildReleasesDefaultsAuthority(pageDefaultsService, extra = {}) {
  const description = pageDefaultsService.describeSavedDefaults(RELEASES_PAGE_DEFAULTS);
  const defaults = pageDefaultsService.resolveGlobalPageDefaults(RELEASES_PAGE_DEFAULTS);
  const fallbacks = Object.fromEntries(RELEASES_DEFAULT_FIELDS.map((field) => [
    field,
    pageDefaultsService.getFallback(RELEASES_PAGE_DEFAULTS, field),
  ]));
  const saved = Object.fromEntries(RELEASES_DEFAULT_FIELDS.map((field) => [field, {
    stored: description.options[field].global.stored,
    valid: description.options[field].global.valid,
  }]));
  const savedKeys = RELEASES_DEFAULT_FIELDS.filter((field) => saved[field].stored);
  return {
    page: RELEASES_PAGE_DEFAULTS,
    fields: [...RELEASES_DEFAULT_FIELDS],
    multiFields: [],
    fallbacks,
    defaults,
    saved,
    savedKeys,
    hasSavedDefaults: savedKeys.length > 0,
    generation: pageDefaultsService.getMutationGeneration(RELEASES_PAGE_DEFAULTS),
    revision: fingerprintReleasesDefaults(JSON.stringify({ defaults, saved })),
    resetFiltersUrl: '/releases',
    ...extra,
  };
}

function serializeReleasesAuthorityJson(authority) {
  return JSON.stringify(authority).replace(/</g, '\\u003c');
}

// The Projects multi-select model: every option the backend offers (active
// Projects plus selected historical ones, never derived from the current
// results page) and, first, each selected ID the backend could not resolve,
// as a checked "Unavailable project" row so the restriction survives the next
// filter change instead of silently broadening the results.
function buildReleasesProjectFilterModel(projectOptions, selectedProjectIds) {
  const selectedValues = (selectedProjectIds ?? []).map(String);
  const known = new Set(projectOptions.map((project) => String(project.id)));
  const unavailable = selectedValues
    .filter((value) => !known.has(value))
    .map((value) => ({
      value,
      label: `Unavailable project (ID ${value})`,
      selected: true,
      classes: 'releases-project-option--unavailable',
      attributes: [['data-releases-unavailable-project', true]],
    }));
  return {
    options: [
      ...unavailable,
      ...projectOptions.map((project) => ({
        value: String(project.id),
        label: project.title,
        selected: selectedValues.includes(String(project.id)),
      })),
    ],
    selectedValues,
  };
}

// The Project Types multi-select options: the stable catalogue values (never
// display labels) from projectOptionCatalogueService.getProjectTypeCatalogue().
function buildReleasesProjectTypeOptions(req, selectedProjectTypes) {
  const service = req.app?.locals?.projectOptionCatalogueService;
  const catalogue = typeof service?.getProjectTypeCatalogue === 'function' ? service.getProjectTypeCatalogue() : [];
  const selected = new Set(selectedProjectTypes ?? []);
  return catalogue
    .filter((entry) => typeof entry?.value === 'string' && entry.value !== '' && entry.value !== 'all')
    .map((entry) => ({ value: entry.value, label: entry.label ?? entry.value, selected: selected.has(entry.value) }));
}

function buildReleasesRenderExtras({
  pageDefaultsService,
  defaultsDialogOpen,
  defaultsSubmittedValues,
  defaultsErrors,
  notice,
}) {
  return {
    releasesDefaults: buildPageDefaultsDialogModel({
      pageDefaultsService,
      page: RELEASES_PAGE_DEFAULTS,
      labels: RELEASES_DEFAULT_LABELS,
      submittedValues: defaultsSubmittedValues,
      errors: defaultsErrors,
    }),
    releasesDefaultsDialogOpen: Boolean(defaultsDialogOpen),
    releasesDefaultsNotice: notice,
  };
}

function getReleasePageDefaultsService(req, pageDefaultsKey) {
  const service = req.app?.locals?.pageDefaultsService;
  if (!service) {
    throw new Error(`Release page "${pageDefaultsKey}" requires app.locals.pageDefaultsService.`);
  }
  return service;
}

function getReleaseListAssetRepository(req) {
  const repository = req.app?.locals?.assetScanner?.repository;
  if (!repository) {
    throw new Error('Releases asset scope requires app.locals.assetScanner.repository.');
  }
  return repository;
}

function createBadRequest(message) {
  const err = new Error(message);
  err.status = 400;
  return err;
}

// A supplied asset scope is never dropped or broadened: a malformed, empty,
// unsafe or repeated value is a client error and a vanished asset is 404, so
// the list cannot silently fall back to every release.
function resolveReleaseListAssetScope(req, rawQuery, projectService = null) {
  if (!rawQuery || !Object.hasOwn(rawQuery, 'asset')) return null;
  const raw = rawQuery.asset;
  if (typeof raw !== 'string' || !/^[1-9]\d*$/.test(raw)) {
    throw createBadRequest('Invalid asset filter.');
  }
  const assetId = Number(raw);
  if (!Number.isSafeInteger(assetId)) throw createBadRequest('Invalid asset filter.');

  const asset = getReleaseListAssetRepository(req).findById(assetId);
  if (!asset) throw createNotFound();
  const project = projectService ? projectService.findById(asset.project_id) : null;
  return {
    id: asset.id,
    filename: asset.filename,
    projectId: asset.project_id,
    projectTitle: project?.title || null,
  };
}

function resolveReleasePresentation(rawQuery, pageDefaultsService, pageDefaultsKey) {
  const query = rawQuery && typeof rawQuery === 'object' ? rawQuery : {};
  const presentation = {};

  for (const option of ['sort', 'order']) {
    const fallback = pageDefaultsService.getFallback(pageDefaultsKey, option);
    const savedValue = pageDefaultsService.resolve(pageDefaultsKey, option);
    const explicit = Object.hasOwn(query, option);
    const explicitValue = query[option] === undefined ? null : query[option];
    const value = explicit
      ? pageDefaultsService.resolve(pageDefaultsKey, option, explicitValue)
      : savedValue;

    presentation[option] = { value, fallback, savedValue, explicit };
  }

  return {
    sort: presentation.sort.value,
    order: presentation.order.value,
    options: presentation,
  };
}

function shouldIncludeReleaseManagementOption(presentation, option) {
  const setting = presentation.options[option];
  return setting.value !== setting.fallback
    || (setting.explicit && setting.savedValue !== setting.fallback);
}

function buildReleaseManagementUrlQuery(
  normalizedFilters,
  presentation,
  currentPage = normalizedFilters.page,
) {
  const query = {};

  if (normalizedFilters.assetId != null) query.asset = String(normalizedFilters.assetId);
  if (normalizedFilters.search) query.search = normalizedFilters.search;
  // One selection keeps the legacy scalar form; several serialize as repeated
  // values (never comma-joined) in the normalized deterministic order.
  const projectValues = (normalizedFilters.projectIds ?? []).map(String);
  if (projectValues.length === 1) query.project = projectValues[0];
  else if (projectValues.length > 1) query.project = projectValues;
  const typeValues = [...(normalizedFilters.projectTypes ?? [])];
  if (typeValues.length === 1) query.type = typeValues[0];
  else if (typeValues.length > 1) query.type = typeValues;
  if (normalizedFilters.schedule !== null) query.schedule = normalizedFilters.schedule;
  if (normalizedFilters.includeArchived) query.includeArchived = '1';
  // A null presentation (the Reset defaults temporary context) leaves
  // Sort/Order to the defaults.
  if (presentation && shouldIncludeReleaseManagementOption(presentation, 'sort')) query.sort = presentation.sort;
  if (presentation && shouldIncludeReleaseManagementOption(presentation, 'order')) query.order = presentation.order;
  if (currentPage > 1) query.page = String(currentPage);
  if (normalizedFilters.pageSize !== PAGE_SIZE) query.pageSize = String(normalizedFilters.pageSize);
  return query;
}

function buildReleaseManagementRenderQuery(normalizedFilters, presentation, currentPage = normalizedFilters.page) {
  return {
    asset: normalizedFilters.assetId == null ? undefined : String(normalizedFilters.assetId),
    search: normalizedFilters.search || undefined,
    // Legacy scalar alias (exactly one selection) for the single-select
    // Project control; projectIds/type carry the full selections.
    project: normalizedFilters.projectId === null ? undefined : String(normalizedFilters.projectId),
    projectIds: (normalizedFilters.projectIds ?? []).map(String),
    type: [...(normalizedFilters.projectTypes ?? [])],
    schedule: normalizedFilters.schedule || undefined,
    includeArchived: normalizedFilters.includeArchived ? '1' : undefined,
    sort: presentation.sort,
    order: presentation.order,
    page: currentPage > 1 ? String(currentPage) : undefined,
    pageSize: String(normalizedFilters.pageSize),
  };
}

function buildReleaseManagementClearOverrides() {
  return {
    asset: null,
    search: null,
    project: null,
    type: null,
    schedule: null,
    includeArchived: null,
    sort: null,
    order: null,
    page: null,
  };
}

function hasReleaseManagementPresentationQuery(rawQuery) {
  return ['sort', 'order'].some((option) => Object.hasOwn(rawQuery, option));
}

function shouldRedirectToSavedReleaseManagementDefaults(
  rawQuery,
  presentation,
  { preserveDefaultsDialog = false } = {},
) {
  if (preserveDefaultsDialog && rawQuery.defaults === '1') return false;
  if (hasReleaseManagementPresentationQuery(rawQuery)) return false;

  return ['sort', 'order'].some((option) => {
    const setting = presentation.options[option];
    return setting.value !== setting.fallback;
  });
}

function resolveReleaseAssetView(rawQuery) {
  return rawQuery && rawQuery.view === 'list' ? 'list' : RELEASE_ASSET_DEFAULT_VIEW;
}

function buildReleaseDetailPageUrl(releaseId, rawQuery = {}) {
  const currentView = rawQuery && (rawQuery.view === 'grid' || rawQuery.view === 'list')
    ? rawQuery.view
    : null;

  return function pageUrl(overrides = {}) {
    const query = {};
    if (currentView === 'list') query.view = currentView;

    for (const [key, value] of Object.entries(overrides)) {
      if (key !== 'view') continue;
      if (value === 'list') {
        query.view = value;
      } else if (value === 'grid') {
        delete query.view;
      }
    }

    const search = new URLSearchParams(query).toString();
    return search ? `/releases/${releaseId}?${search}` : `/releases/${releaseId}`;
  };
}

function buildSocialPrepPublishModel(req, release, releaseAssets, selectedPlatforms) {
  const socialPrepSettingsService = req?.app?.locals?.socialPrepSettingsService;
  if (!socialPrepSettingsService?.isEnabled?.()) return null;

  const platforms = selectedPlatforms;
  return {
    platforms,
    content: buildSocialContent({ release, releaseAssets, platforms }),
  };
}

const KEEP_CURRENT_PROJECT_STATUS_OPTION = Object.freeze({ value: '', label: 'Keep current status' });

/**
 * Review & Publish Project status model: the persisted status (read-only)
 * plus the optional target selector sourced from the live editable Project
 * status catalogue, the same one the Project edit form uses.
 */
function buildPublishProjectStatusModel(req, project, submittedStatus) {
  const statusCatalogue = presentProjectOptionCatalogue(
    getReleasePageDefaultsService(req, 'new_project').getOptionCatalogue('new_project', 'status'),
    'status',
  );
  const options = [
    KEEP_CURRENT_PROJECT_STATUS_OPTION,
    ...statusCatalogue
      .filter(({ value }) => value !== ARCHIVED_PROJECT_STATUS)
      .map(({ value, label }) => ({ value, label: label || value })),
  ];
  const selectedOption = options.find(({ value }) => typeof submittedStatus === 'string' && value === submittedStatus)
    || KEEP_CURRENT_PROJECT_STATUS_OPTION;
  return {
    current: project?.status || null,
    currentOption: statusCatalogue.find(({ value }) => value === project?.status) || null,
    options,
    selected: selectedOption.value,
    summary: selectedOption.label,
  };
}

// One-time Manage Assets Save confirmation. Each completed Save (and only a
// completed Save: the ticket is issued after selectAssets returns) gets its
// own unpredictable ticket, held server-side against that release, and its
// 302 goes to /releases/:id?assetsSaved=<ticket>. The Release Detail GET for
// that release consumes the ticket and shows the confirmation once. A ticket
// that is missing, malformed, unknown, expired, already consumed or issued
// for another release shows nothing, so an unrelated visit can never claim
// (or swallow) another Save's confirmation, and overlapping Saves confirm
// independently. The URL carries only the opaque ticket, never membership.
//
// Tickets live in memory, per router (so per app instance), bounded by count
// and expired lazily on each issue/consume: no timers, no database. A ticket
// not followed within the lifetime, evicted by newer ones, or lost to a
// server restart only loses the transient message; the Save stays persisted.
const RELEASE_ASSETS_SAVED_PARAM = 'assetsSaved';
const RELEASE_ASSETS_SAVED_TTL_MS = 2 * 60 * 1000;
const RELEASE_ASSETS_SAVED_MAX_TICKETS = 256;
const RELEASE_ASSETS_SAVED_TICKET_PATTERN = /^[A-Za-z0-9_-]{43}$/u;
const RELEASE_ASSETS_SAVED_MESSAGE = 'Assets saved successfully.';
// B3-F1's unsigned release-ID flash cookie. It no longer proves anything; a
// Release Detail GET that still carries one only clears it.
const OBSOLETE_RELEASE_ASSETS_SAVED_COOKIE = 'creatorcrate_release_assets_saved';

function createReleaseAssetsSavedConfirmations({
  ttlMs = RELEASE_ASSETS_SAVED_TTL_MS,
  maxTickets = RELEASE_ASSETS_SAVED_MAX_TICKETS,
} = {}) {
  // Insertion-ordered; every ticket has the same lifetime, so the oldest
  // (first) entries are the first to expire.
  const tickets = new Map();

  function prune(now) {
    for (const [ticket, entry] of tickets) {
      if (entry.expiresAt > now && tickets.size <= maxTickets) break;
      tickets.delete(ticket);
    }
  }

  return {
    issue(releaseId) {
      const now = Date.now();
      prune(now);
      let ticket;
      do {
        ticket = crypto.randomBytes(32).toString('base64url');
      } while (tickets.has(ticket));
      tickets.set(ticket, { releaseId, expiresAt: now + ttlMs });
      prune(now);
      return ticket;
    },
    // Synchronous lookup-and-delete: two requests can never both consume one
    // ticket. A ticket presented on another release is left for its own.
    consume(ticket, releaseId) {
      const now = Date.now();
      prune(now);
      if (typeof ticket !== 'string' || !RELEASE_ASSETS_SAVED_TICKET_PATTERN.test(ticket)) return false;
      const entry = tickets.get(ticket);
      if (!entry || entry.releaseId !== releaseId) return false;
      tickets.delete(ticket);
      return entry.expiresAt > now;
    },
  };
}

function buildReleaseAssetsSavedLocation(releaseId, ticket) {
  return `/releases/${releaseId}?${RELEASE_ASSETS_SAVED_PARAM}=${ticket}`;
}

function consumeReleaseAssetsSavedConfirmation(req, res, releaseId, confirmations) {
  if (parseCookies(req.headers.cookie)[OBSOLETE_RELEASE_ASSETS_SAVED_COOKIE] !== undefined) {
    res.clearCookie(OBSOLETE_RELEASE_ASSETS_SAVED_COOKIE, {
      httpOnly: true,
      sameSite: 'lax',
      secure: req.secure === true,
      path: `/releases/${releaseId}`,
    });
  }
  if (!Object.hasOwn(req.query, RELEASE_ASSETS_SAVED_PARAM)) return false;
  // A ticket-bearing Release Detail is never reused from the HTTP cache, so
  // Back/Forward re-requests it and the consumed ticket shows nothing.
  res.set('Cache-Control', 'no-store');
  return confirmations.consume(req.query[RELEASE_ASSETS_SAVED_PARAM], releaseId);
}

function buildReleaseDetailRenderModel({
  appName,
  releaseService,
  release,
  project,
  releaseAssets,
  req,
  errors = {},
  publishDialogOpen = false,
  publishDialogForm = null,
}) {
  const selectedAssets = Array.isArray(releaseAssets) ? releaseAssets : [];
  const projectArchived = isProjectArchived(project);
  const editAvailable = !release.archived_at && !projectArchived;
  const publishAvailable = editAvailable && release.published_date == null;
  const savedPlatforms = listSelectedReleasePlatforms(req, release.id);
  // The Edit Release dialog always renders closed: the shared async
  // controller loads the JSON edit model on open. The ?edit=1 deep link only
  // marks the dialog so that controller opens this release on load.
  const releaseEditForm = {
    values: {
      ...releaseToFormValues(release),
      selectedPlatforms: savedPlatforms,
    },
    errors: {},
  };
  const editDeepLink = editAvailable && req?.query?.edit === '1';
  const resolvedPublishDialogForm = publishDialogForm || {
    prefillDate: release.published_date || getLocalTodayIso(),
    errors: {},
  };
  // Always carry reset values so an abandoned Update project status choice
  // (and the custom dropdown summary) returns to Keep current status on close.
  resolvedPublishDialogForm.resetValues = {
    publishedDate: release.published_date || getLocalTodayIso(),
    projectStatus: '',
  };
  const socialPreparation = buildReleaseSocialPrepPresentation(
    req.app.locals.socialPrepRepository.listPlatformsByReleaseId(release.id),
    req.app.locals.socialPrepSettingsService.getSettings(),
    { allowActions: editAvailable && release.published_date != null },
  );
  const companionAction = editAvailable && release.published_date != null
    ? req.app.locals.socialPrepService.getCompanionAction(release.id)
    : null;
  if (companionAction) {
    socialPreparation.companionAction = {
      ...companionAction,
      label: companionAction.mode === 'reissue'
        ? 'Retry opening companion'
        : companionAction.mode === 'reprepare'
          ? 'Reopen publishing companion'
          : 'Open publishing companion',
      autoLaunch: req?.query?.prep === '1',
    };
  }

  return {
    appName,
    release,
    project,
    projectArchived,
    releaseAssets: selectedAssets,
    assetCount: selectedAssets.length,
    assetPresentation: releaseService.getReleaseAssetPresentation(release.id, selectedAssets, req.res.locals.clockFormat),
    view: resolveReleaseAssetView(req?.query),
    pageUrl: buildReleaseDetailPageUrl(release.id, req?.query),
    errors,
    releaseEditForm,
    editDeepLink,
    releaseSignatureConfiguration: getReleaseSignatureConfiguration(req),
    platformChoices: getReleasePlatformChoices(req, savedPlatforms),
    publishDialogOpen: publishAvailable && !editDeepLink && (publishDialogOpen || req?.query?.publish === '1'),
    publishDialogForm: resolvedPublishDialogForm,
    publishProjectStatus: publishAvailable
      ? buildPublishProjectStatusModel(req, project, resolvedPublishDialogForm.projectStatus)
      : null,
    socialPrepPublish: publishAvailable ? buildSocialPrepPublishModel(req, release, selectedAssets, savedPlatforms) : null,
    socialPreparation,
  };
}

function buildReleaseAssetPageQuery(viewModel, rawQuery = {}) {
  const filters = viewModel.assetFilters || viewModel.candidateFilters || {};
  const page = viewModel.assetPageNumber ?? viewModel.candidatePage ?? 1;
  const pageSize = viewModel.assetPageSize ?? viewModel.candidatePageSize ?? 25;
  const query = {};
  if (filters.search) query.search = filters.search;
  if (filters.extension) query.extension = filters.extension;
  if (viewModel.activeCategoryId !== null) query.category = String(viewModel.activeCategoryId);
  // 'selected' is the default Selection and stays implicit.
  if (filters.selection === 'all') query.selection = 'all';
  if (page > 1) query.page = String(page);
  if (pageSize !== 25) query.pageSize = String(pageSize);
  if (rawQuery && (rawQuery.view === 'grid' || rawQuery.view === 'list')) query.view = rawQuery.view;
  return query;
}

function buildOffPageSelectedAssetIds(releaseAssets, assetPresentation) {
  const visibleIds = new Set(
    (Array.isArray(assetPresentation?.assets) ? assetPresentation.assets : [])
      .map((asset) => String(asset.id)),
  );
  return (Array.isArray(releaseAssets) ? releaseAssets : [])
    .map((asset) => asset?.asset_id)
    .filter((assetId) => assetId !== undefined && assetId !== null && !visibleIds.has(String(assetId)));
}

function buildSelectedAssetIds(releaseAssets) {
  return (Array.isArray(releaseAssets) ? releaseAssets : [])
    .map((asset) => asset?.asset_id)
    .filter((assetId) => assetId !== undefined && assetId !== null);
}

function buildAssetPageRenderModel(
  releaseId,
  req,
  viewModel,
  { releaseAssets = viewModel.releaseAssets, assetPresentation = viewModel.assetPresentation, errors = {} } = {},
) {
  const pagePresentation = assetPresentation || {};
  return {
    release: viewModel.release,
    project: viewModel.project,
    projectArchived: isProjectArchived(viewModel.project),
    releaseAssets,
    assetPresentation: pagePresentation,
    categories: viewModel.categories,
    categoryNavigation: viewModel.categoryNavigation,
    categoryFilterOptions: buildCategoryFilterOptions(viewModel.categories, viewModel.categoryNavigation),
    activeCategoryId: viewModel.activeCategoryId,
    assetPage: viewModel.assetPage,
    assetTotal: viewModel.assetTotal,
    assetPageNumber: viewModel.assetPageNumber,
    assetPageSize: viewModel.assetPageSize,
    assetPageCount: viewModel.assetPageCount,
    assetFilters: viewModel.assetFilters,
    assetExtensions: viewModel.assetExtensions,
    candidates: viewModel.candidates,
    candidateTotal: viewModel.candidateTotal,
    candidatePage: viewModel.candidatePage,
    candidatePageSize: viewModel.candidatePageSize,
    candidatePageCount: viewModel.candidatePageCount,
    candidateFilters: viewModel.candidateFilters,
    candidateExtensions: viewModel.candidateExtensions,
    eligibleAssetCount: viewModel.eligibleAssetCount,
    eligibleCandidateCount: viewModel.eligibleCandidateCount,
    offPageSelectedAssetIds: buildOffPageSelectedAssetIds(releaseAssets, pagePresentation),
    persistedSelectedAssetIds: buildSelectedAssetIds(viewModel.releaseAssets),
    view: resolveReleaseAssetView(req.query),
    errors,
    pageUrl: buildAssetPageUrl(releaseId, buildReleaseAssetPageQuery(viewModel, req.query)),
    releaseAssetActionUrl: (assetId, action) => buildReleaseAssetActionUrl(
      releaseId,
      viewModel,
      req.query,
      assetId,
      action,
    ),
  };
}

/**
 * Render the asset management page with an error message.
 * Preserves candidate filter and explicit view state from the current request.
 * Pagination URLs always target the GET route (/releases/:id/assets),
 * never the POST mutation path.
 * @param {import('express').Request} req
 * @param {import('express').Response} res
 * @param {number} releaseId
 * @param {object} errors
 * @param {object} deps - { releaseService, appName }
 */
function renderAssetPageWithError(req, res, releaseId, errors, deps = {}) {
  const { releaseService, appName } = deps;
  const viewModel = releaseService.getReleaseAssetManagementPage(releaseId, req.query, res.locals.clockFormat);
  res.status(422).render('releases/assets.njk', {
    appName,
    ...buildAssetPageRenderModel(releaseId, req, viewModel, { errors }),
    roles: RELEASE_ASSET_ROLES,
  });
}

function parseListQuery(raw) {
  const search = typeof raw.search === 'string' ? raw.search.trim() : '';
  const sortBy = SORT_OPTIONS.includes(raw.sort) ? raw.sort : 'updated';
  const order = raw.order === 'asc' ? 'asc' : 'desc';

  let page = Number.parseInt(raw.page, 10);
  if (!Number.isInteger(page) || page < 1) {
    page = 1;
  }

  const includeArchived = raw.includeArchived === '1';

  return {
    search,
    sortBy,
    order,
    page,
    includeArchived,
    limit: PAGE_SIZE,
    offset: (page - 1) * PAGE_SIZE,
  };
}

function parseReleaseInput(body) {
  const input = {
    // Always forwarded, exactly as sent, so a missing or malformed value is
    // rejected rather than silently skipping the Release link guard.
    expectedPatreonUrl: Object.hasOwn(body, 'expectedPatreonUrl') ? body.expectedPatreonUrl : undefined,
    title: body.title,
    description: body.description,
    notes: body.notes,
    plannedDate: body.plannedDate || null,
    plannedTime: body.plannedTime || null,
    publishedDate: body.publishedDate || null,
    patreonUrl: body.patreonUrl || null,
  };
  if (Object.hasOwn(body, 'selectedPlatformsPresent')) {
    if (body.selectedPlatformsPresent !== '1') {
      throw new ReleaseValidationError({ selectedPlatforms: 'Invalid platform selection.' });
    }
    input.selectedPlatforms = readSubmittedSocialPlatforms(body.selectedPlatforms);
  }
  return input;
}

function plannedDateTimeToFormValues(release) {
  if (!release.planned_date) {
    return { plannedDate: '', plannedTime: '' };
  }

  const dateStr = String(release.planned_date);
  if (/^\d{4}-\d{2}-\d{2}$/.test(dateStr)) {
    return { plannedDate: dateStr, plannedTime: release.planned_time || '' };
  }

  const match = dateStr.match(/^(\d{4}-\d{2}-\d{2})\s+(\d{2}):(\d{2}):\d{2}$/);
  if (match) {
    return { plannedDate: match[1], plannedTime: `${match[2]}:${match[3]}` };
  }

  return { plannedDate: dateStr, plannedTime: release.planned_time || '' };
}

function releaseToFormValues(release) {
  const { plannedDate, plannedTime } = plannedDateTimeToFormValues(release);

  return {
    title: release.title,
    description: release.description,
    notes: release.notes,
    plannedDate,
    plannedTime,
    publishedDate: release.published_date || '',
    patreonUrl: release.patreon_url || '',
  };
}

function wantsJson(req) {
  return req.accepts(['html', 'json']) === 'json';
}

function listSelectedReleasePlatforms(req, releaseId) {
  return req.app.locals.socialPrepRepository.listPlatformsByReleaseId(releaseId)
    .filter((row) => row.is_selected === 1).map((row) => row.platform);
}

/**
 * Authoritative state for populating an Edit Release dialog. Saved platforms
 * that are no longer configured stay selectable (and are reported separately)
 * so editing other fields never silently drops them.
 */
function buildReleaseEditModel(req, release, project) {
  const selectedPlatforms = listSelectedReleasePlatforms(req, release.id);
  const configuredPlatforms = new Set(req.app.locals.socialPrepSettingsService.getPlatforms());
  const values = releaseToFormValues(release);
  const published = release.published_date != null;
  return {
    release: {
      id: release.id,
      projectId: release.project_id,
      projectTitle: project?.title ?? null,
      title: release.title,
      plannedDate: values.plannedDate || null,
      plannedTime: values.plannedTime || null,
      publishedDate: release.published_date || null,
      published,
      updatedAt: release.updated_at ?? null,
    },
    values: {
      ...values,
      description: values.description ?? '',
      notes: values.notes ?? '',
      selectedPlatforms,
    },
    platformOptions: getReleasePlatformChoices(req, selectedPlatforms)
      .map((option) => ({ ...option, configured: configuredPlatforms.has(option.value) })),
    unconfiguredSelectedPlatforms: selectedPlatforms.filter((platform) => !configuredPlatforms.has(platform)),
    eligibility: { editable: true, archivable: !published, deletable: true },
    actions: {
      update: `/releases/${release.id}`,
      detail: `/releases/${release.id}`,
      archive: published ? null : `/releases/${release.id}/archive`,
      delete: `/releases/${release.id}/delete`,
    },
  };
}

const RELEASE_EDIT_TEXT_FIELDS = Object.freeze([
  'title', 'description', 'notes', 'plannedDate', 'plannedTime', 'publishedDate', 'patreonUrl',
]);

// Echo only the editable fields the request actually carried: omitted fields
// keep their stored values on update, so reporting them as blank would mislead.
function submittedReleaseEditValues(req, releaseId) {
  const body = req.body !== null && typeof req.body === 'object' ? req.body : {};
  const values = {};
  for (const field of RELEASE_EDIT_TEXT_FIELDS) {
    if (typeof body[field] === 'string') values[field] = body[field];
  }
  values.selectedPlatforms = Object.hasOwn(body, 'selectedPlatformsPresent')
    ? readSubmittedSocialPlatforms(body.selectedPlatforms).filter((platform) => typeof platform === 'string')
    : listSelectedReleasePlatforms(req, releaseId);
  return values;
}

function sendReleaseEditJsonError(res, status, code, message, extra = {}) {
  return res.status(status).json({ status: 'error', code, message, ...extra });
}

function sendReleaseNotFoundJson(res) {
  return sendReleaseEditJsonError(res, 404, 'RELEASE_NOT_FOUND', 'Release not found.');
}

// The confirmed archive state of a release record, for the Archive JSON
// answers; nothing beyond what the record itself holds.
function presentArchivedRelease(release) {
  return {
    id: release.id,
    projectId: release.project_id,
    title: release.title,
    url: `/releases/${release.id}`,
    archived: Boolean(release.archived_at),
    archivedAt: release.archived_at ?? null,
    published: release.published_date != null,
    publishedDate: release.published_date ?? null,
    plannedDate: release.planned_date ?? null,
  };
}

/**
 * WP11B-1: the enhanced Release Archive (Edit Release dialog). The service,
 * its rules (an existing release, not already archived, in a project that is
 * not archived) and its activity log are unchanged; this only says what
 * happened:
 * - 200 outcome 'archived': this request archived the release.
 * - 409 RELEASE_ALREADY_ARCHIVED, outcome 'refused': it was archived before
 *   this request (the service refuses a second archive); nothing changed.
 * - 409 PROJECT_ARCHIVED, outcome 'refused': the parent project is archived,
 *   so the release is read-only; nothing changed.
 * - 404 RELEASE_NOT_FOUND, outcome 'refused': no such release.
 * - 500 RELEASE_ARCHIVE_FAILED, outcome 'failed': the service failed and the
 *   record, read again in the same synchronous request, is still active, so
 *   nothing was archived.
 * - 500 RELEASE_ARCHIVE_UNKNOWN, outcome 'unknown': the service failed and
 *   the record could not be shown to be unchanged.
 * Messages never carry backend detail.
 */
function handleReleaseArchiveJson(res, releaseService, projectService, id) {
  res.set('Cache-Control', 'no-store');
  res.vary('Accept');
  const refuse = (status, code, message, extra = {}) => sendReleaseEditJsonError(res, status, code, message, {
    outcome: 'refused', ...extra,
  });
  if (id === null) return refuse(404, 'RELEASE_NOT_FOUND', 'Release not found.');

  let existing;
  let project;
  try {
    existing = releaseService.findRelease(id);
    project = existing ? projectService.findById(existing.project_id) : null;
  } catch {
    // Nothing has been attempted yet.
    return sendReleaseEditJsonError(res, 500, 'RELEASE_ARCHIVE_FAILED',
      'Release archive failed. Nothing was archived. Please try again.', { outcome: 'failed' });
  }
  if (!existing) return refuse(404, 'RELEASE_NOT_FOUND', 'Release not found.');
  if (existing.archived_at) {
    return refuse(409, 'RELEASE_ALREADY_ARCHIVED', 'This release was already archived. Nothing was changed.', {
      releaseId: existing.id,
      projectId: existing.project_id,
      release: presentArchivedRelease(existing),
    });
  }
  if (isProjectArchived(project)) {
    return refuse(409, 'PROJECT_ARCHIVED',
      'The parent project is archived, so this release is read-only. Nothing was archived.', {
        releaseId: existing.id,
        projectId: existing.project_id,
      });
  }

  try {
    const archived = releaseService.archiveRelease(id);
    if (!archived?.archived_at) throw new Error('Archive returned no archived record.');
    return res.json({
      status: 'success',
      outcome: 'archived',
      message: `Release “${archived.title}” archived.`,
      releaseId: archived.id,
      projectId: archived.project_id,
      release: presentArchivedRelease(archived),
      urls: {
        release: `/releases/${archived.id}`,
        releases: '/releases',
        project: `/projects/${archived.project_id}`,
      },
      refreshRequired: true,
    });
  } catch (err) {
    // The service re-reads the release itself, so its own refusals still say
    // exactly what held.
    if (err instanceof ReleaseNotFoundError) return refuse(404, 'RELEASE_NOT_FOUND', 'Release not found.');
    if (err instanceof ReleaseParentArchivedError) {
      return refuse(409, 'PROJECT_ARCHIVED',
        'The parent project is archived, so this release is read-only. Nothing was archived.', {
          releaseId: id, projectId: existing.project_id,
        });
    }
    // The service and its database are synchronous, so no other request ran
    // between its failure and this read: a still-active record proves that
    // nothing was archived. Anything else is not proof either way.
    let current = null;
    try { current = releaseService.findRelease(id); } catch { current = null; }
    if (err instanceof ReleaseArchivedError && current?.archived_at) {
      return refuse(409, 'RELEASE_ALREADY_ARCHIVED', 'This release was already archived. Nothing was changed.', {
        releaseId: current.id, projectId: current.project_id, release: presentArchivedRelease(current),
      });
    }
    if (current && !current.archived_at) {
      return sendReleaseEditJsonError(res, 500, 'RELEASE_ARCHIVE_FAILED',
        'Release archive failed. Nothing was archived. Please try again.', { outcome: 'failed', releaseId: current.id });
    }
    return sendReleaseEditJsonError(res, 500, 'RELEASE_ARCHIVE_UNKNOWN',
      'Could not confirm whether the release was archived.', { outcome: 'unknown', releaseId: id });
  }
}

// Where the native Delete redirects, and the only destination the enhanced
// Delete reports.
const RELEASE_DELETE_DESTINATION = '/releases';

/**
 * WP11B-2: the enhanced Release Delete (Edit Release dialog). The service,
 * its rules (an existing release, not archived, in a project that is not
 * archived; a published release may be deleted) and its activity log are
 * unchanged. Delete is database-only: the release row goes, and the
 * existing ON DELETE CASCADE foreign keys remove its asset selections, social
 * preparation and notification rows; project assets and files are untouched.
 * This only says what happened:
 * - 200 outcome 'deleted': this request deleted the release.
 * - 404 RELEASE_NOT_FOUND, outcome 'refused': no such release (never
 *   existed, or already deleted); this request deleted nothing.
 * - 409 RELEASE_ARCHIVED, outcome 'refused': archived releases cannot be
 *   deleted; nothing changed.
 * - 409 PROJECT_ARCHIVED, outcome 'refused': the parent project is archived,
 *   so the release is read-only; nothing changed.
 * - 500 RELEASE_DELETE_FAILED, outcome 'failed': the service failed and the
 *   release, read again in the same synchronous request, still exists, so
 *   nothing was deleted (the delete is a single statement).
 * - 500 RELEASE_DELETE_UNKNOWN, outcome 'unknown': the service failed and the
 *   release could not be shown to still exist.
 * Messages never carry backend detail.
 */
function handleReleaseDeleteJson(res, releaseService, projectService, id) {
  res.set('Cache-Control', 'no-store');
  res.vary('Accept');
  const refuse = (status, code, message, extra = {}) => sendReleaseEditJsonError(res, status, code, message, {
    outcome: 'refused', ...extra,
  });
  const notFound = () => refuse(404, 'RELEASE_NOT_FOUND', 'Release not found. Nothing was deleted.');
  const archivedRelease = (release) => refuse(409, 'RELEASE_ARCHIVED',
    'Archived releases cannot be deleted. Nothing was deleted.', {
      releaseId: release.id, projectId: release.project_id,
    });
  const archivedProject = (release) => refuse(409, 'PROJECT_ARCHIVED',
    'The parent project is archived, so this release is read-only. Nothing was deleted.', {
      releaseId: release.id, projectId: release.project_id,
    });
  if (id === null) return notFound();

  let existing;
  let project;
  try {
    existing = releaseService.findRelease(id);
    project = existing ? projectService.findById(existing.project_id) : null;
  } catch {
    // Nothing has been attempted yet.
    return sendReleaseEditJsonError(res, 500, 'RELEASE_DELETE_FAILED',
      'Release delete failed. Nothing was deleted. Please try again.', { outcome: 'failed' });
  }
  if (!existing) return notFound();
  // The service checks the project first; so does this answer.
  if (isProjectArchived(project)) return archivedProject(existing);
  if (existing.archived_at) return archivedRelease(existing);

  let deleted;
  try {
    deleted = releaseService.deleteRelease(id);
  } catch (err) {
    // The service re-reads the release itself, so its own refusals still say
    // exactly what held.
    if (err instanceof ReleaseNotFoundError) return notFound();
    if (err instanceof ReleaseParentArchivedError) return archivedProject(existing);
    if (err instanceof ReleaseArchivedError) return archivedRelease(existing);
    // The service and its database are synchronous, so no other request ran
    // between its failure and this read: a release that still exists proves
    // nothing was deleted. Anything else is not proof either way.
    let current = null;
    try { current = releaseService.findRelease(id); } catch { current = null; }
    if (current) {
      return sendReleaseEditJsonError(res, 500, 'RELEASE_DELETE_FAILED',
        'Release delete failed. Nothing was deleted. Please try again.', { outcome: 'failed', releaseId: current.id });
    }
    return sendReleaseEditJsonError(res, 500, 'RELEASE_DELETE_UNKNOWN',
      'Could not confirm whether the release was deleted.', { outcome: 'unknown', releaseId: id });
  }
  // No row removed: this request deleted nothing. Said as a refusal only when
  // the release is shown to be gone (it went before the statement ran).
  if (!deleted) {
    let current = null;
    let readable = true;
    try { current = releaseService.findRelease(id); } catch { readable = false; }
    if (readable && !current) return notFound();
    return sendReleaseEditJsonError(res, 500, 'RELEASE_DELETE_FAILED',
      'Release delete failed. Nothing was deleted. Please try again.', { outcome: 'failed', releaseId: id });
  }
  return res.json({
    status: 'success',
    outcome: 'deleted',
    message: `Release “${existing.title}” deleted.`,
    releaseId: existing.id,
    projectId: existing.project_id,
    release: {
      id: existing.id,
      projectId: existing.project_id,
      title: existing.title,
      deleted: true,
    },
    redirect: RELEASE_DELETE_DESTINATION,
    refreshRequired: true,
  });
}

// HTML form posts no longer edit releases (there is no page-level Edit form
// to re-render or redirect from); the request is refused before any update.
function createReleaseEditNotAcceptable() {
  const err = new Error('Releases are edited from the Edit Release dialog.');
  err.status = 406;
  return err;
}

function sendReleaseUpdateJsonError(req, res, releaseId, err) {
  if (err instanceof ReleaseNotFoundError) return sendReleaseNotFoundJson(res);
  if (err instanceof ReleaseValidationError) {
    const errors = err.errors || { general: err.message };
    return sendReleaseEditJsonError(res, 422, 'VALIDATION_FAILED',
      errors.general || 'Fix the highlighted fields and try again.', {
        errors,
        values: submittedReleaseEditValues(req, releaseId),
      });
  }
  if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
    return sendReleaseEditJsonError(res, 422,
      err instanceof ReleaseArchivedError ? 'RELEASE_ARCHIVED' : 'PROJECT_ARCHIVED',
      err.message, { errors: { general: err.message } });
  }
  // No submitted values are echoed: the client keeps its whole draft and
  // resolves the newer saved link explicitly.
  if (err instanceof ReleaseLinkConflictError) {
    return sendReleaseEditJsonError(res, 409, err.code,
      'Not saved. The saved Release link changed after this form was loaded.',
      { currentReleaseLink: err.currentReleaseLink });
  }
  return sendReleaseEditJsonError(res, 500, 'SERVER_ERROR', 'Release update failed. Please try again.');
}

function initializeSocialPreparationAfterPublication(req, releaseId) {
  let selectedPlatforms = [];
  try {
    selectedPlatforms = listSelectedReleasePlatforms(req, releaseId);
    const socialPrepSettingsService = req.app?.locals?.socialPrepSettingsService;
    const socialPrepService = req.app?.locals?.socialPrepService;
    if (selectedPlatforms.length > 0 && socialPrepSettingsService?.isEnabled?.()
      && typeof socialPrepService?.initializePlatformState === 'function') {
      const initialized = socialPrepService.initializePlatformState(releaseId, selectedPlatforms);
      return Array.isArray(initialized) && initialized.length > 0;
    }
  } catch (socialPrepError) {
    try {
      req.app?.locals?.applicationLogger?.error?.({
        kind: 'diagnostic',
        subsystem: 'social-preparation',
        event: 'social_preparation.platform_initialization_failed',
        message: 'Social Preparation platform state could not be initialized after publication.',
        context: { releaseId, selectedPlatformCount: selectedPlatforms.length },
        error: socialPrepError,
      });
    } catch {
      // Social Preparation logging must not change the completed publication outcome.
    }
  }
  return false;
}

/**
 * Authoritative publication state of a release: what a Review & Publish dialog
 * host needs to confirm an outcome or to decide whether it can be opened.
 */
function buildReleasePublishModel(release, project) {
  const published = release.published_date != null;
  const archived = Boolean(release.archived_at) || isProjectArchived(project);
  return {
    release: {
      id: release.id,
      projectId: release.project_id,
      title: release.title,
      publishedDate: release.published_date || null,
      published,
      archived,
    },
    eligibility: { publishable: !published && !archived },
    actions: { detail: `/releases/${release.id}`, publish: `/releases/${release.id}/publish` },
  };
}

// The publication state, plus the rendered closed dialog when the release can
// be published, so a page without the dialog can host the same Review & Publish.
function sendReleasePublishModelJson(req, res, next, { appName, releaseService, release, project }) {
  const model = buildReleasePublishModel(release, project);
  if (!model.eligibility.publishable) return res.json({ status: 'success', ...model, dialogHtml: null });
  const renderModel = buildReleaseDetailRenderModel({
    appName,
    releaseService,
    release,
    project,
    releaseAssets: releaseService.listReleaseAssets(release.id),
    req,
  });
  return res.render('releases/publish-dialog-fragment.njk', renderModel, (err, dialogHtml) => {
    if (err) return next(err);
    return res.json({ status: 'success', ...model, dialogHtml });
  });
}

function submittedReleasePublishValues(req) {
  const { publishedDate, projectStatus } = req.body ?? {};
  return {
    publishedDate: typeof publishedDate === 'string' ? publishedDate : '',
    projectStatus: typeof projectStatus === 'string' ? projectStatus : '',
  };
}

function sendReleasePublishJsonError(req, res, releaseId, err, { releaseService, projectService }) {
  if (err instanceof ReleaseNotFoundError) return sendReleaseNotFoundJson(res);
  if (err instanceof ReleaseValidationError) {
    const release = releaseService.findRelease(releaseId);
    if (!release) return sendReleaseNotFoundJson(res);
    const model = buildReleasePublishModel(release, projectService.findById(release.project_id));
    if (model.release.published) {
      return sendReleaseEditJsonError(res, 409, 'RELEASE_ALREADY_PUBLISHED', 'This release is already published.', model);
    }
    const errors = err.errors || { general: err.message };
    return sendReleaseEditJsonError(res, 422, 'VALIDATION_FAILED',
      errors.general || 'Fix the highlighted fields and try again.', {
        errors,
        values: submittedReleasePublishValues(req),
      });
  }
  if (err instanceof ReleaseArchivedError || err instanceof ReleaseParentArchivedError) {
    return sendReleaseEditJsonError(res, 422,
      err instanceof ReleaseArchivedError ? 'RELEASE_ARCHIVED' : 'PROJECT_ARCHIVED',
      err instanceof ReleaseArchivedError
        ? 'This release is archived, so it cannot be published.'
        : 'The parent project is archived, so this release cannot be published.');
  }
  try {
    req.app?.locals?.applicationLogger?.error?.({
      kind: 'diagnostic',
      subsystem: 'releases',
      event: 'release.publish_failed',
      message: 'Release publication failed.',
      context: { releaseId },
      error: err,
    });
  } catch {
    // Logging must not change the reported outcome.
  }
  return sendReleaseEditJsonError(res, 500, 'SERVER_ERROR', 'The release was not published. Please try again.');
}

function parseId(value) {
  const id = parseStrictInt(value);
  return id;
}

/**
 * Read an indexed form field (`name[0]=a&name[1]=b`) as ordered [index, value]
 * pairs. Express's extended parser yields an array for small contiguous
 * indices and an index-keyed object past its array limit; both are accepted.
 * A bare repeated/single value is read positionally. Returns null for any
 * other shape or a non-string value.
 * @param {unknown} raw
 * @returns {Array<[number, string]>|null}
 */
function readIndexedFormField(raw) {
  if (typeof raw === 'string') return [[0, raw]];
  if (Array.isArray(raw)) {
    return raw.every((value) => typeof value === 'string')
      ? raw.map((value, index) => [index, value])
      : null;
  }
  if (!raw || typeof raw !== 'object') return null;
  const pairs = [];
  for (const [key, value] of Object.entries(raw)) {
    if (!/^(0|[1-9]\d{0,5})$/.test(key) || typeof value !== 'string') return null;
    pairs.push([Number(key), value]);
  }
  return pairs.sort((a, b) => a[0] - b[0]);
}

const RELEASE_ASSET_SAVE_INDEXED_FIELDS = ['selectedAssetIds', 'roleAssetIds', 'roles', 'sortOrder'];
// Scalar Save fields: accepted only under their exact bare name. `_csrf` is
// every form's token (already verified by the CSRF middleware); `roleOrder`
// is the compact rejected-Save carrier (readCompactRoleOrder). Together with
// the indexed fields above this is the whole URL-encoded Save field contract.
const RELEASE_ASSET_SAVE_SCALAR_FIELDS = ['_csrf', 'roleOrder'];
const FORM_FIELD_INDEX = /^(0|[1-9]\d{0,5})$/;
// qs's first bracket group (lib/parse.js `brackets`): the key's root is the
// text before it.
const FORM_KEY_FIRST_BRACKET = /\[[^[\]]*]/;

// Decode one URL-encoded component the way qs's default decoder does.
function decodeFormComponent(text) {
  const spaced = text.replace(/\+/g, ' ');
  try {
    return decodeURIComponent(spaced);
  } catch {
    return spaced;
  }
}

/**
 * Read the Manage Assets Save indexed fields from the raw URL-encoded body,
 * keeping each value's ORIGINAL index. Pairs are split and decoded exactly as
 * qs does. For each field every occurrence must use one form:
 * bare `name` or `name[]` (indexed by occurrence, as qs does), or explicit
 * `name[k]` with k a unique non-negative integer of at most six digits.
 * Mixed forms, a repeated index, a non-numeric, oversized or nested index, or
 * a key qs would still parse into the field (e.g. `[roles][0]`) makes that
 * field `valid: false`. Absent fields are not in the map.
 *
 * Every other field name is outside the Save contract and sets
 * `unsupported`: the scalar fields (RELEASE_ASSET_SAVE_SCALAR_FIELDS) are
 * accepted only bare, and any other root — unknown, empty, leading-bracket,
 * dotted (`selectedAssetIds.__proto__`), prototype-rooted
 * (`__proto__[selectedAssetIds]`) or still-encoded after the single qs
 * decode — is refused. The parser drops or relocates such keys, so ignoring
 * them could turn a nonempty submission into an apparently intentional
 * empty Save.
 * @param {string} raw
 * @returns {{ unsupported: boolean, fields: Map<string, { valid: boolean, entries: Array<[number, string]> }> }}
 */
function readRawIndexedFormFields(raw) {
  const state = new Map();
  let unsupported = false;
  const fieldState = (name) => {
    if (!state.has(name)) state.set(name, { valid: true, forms: new Set(), positional: [], indexed: new Map() });
    return state.get(name);
  };
  for (const part of raw.split('&')) {
    if (part === '') continue;
    const bracketEquals = part.indexOf(']=');
    const split = bracketEquals === -1 ? part.indexOf('=') : bracketEquals + 1;
    const key = decodeFormComponent(split === -1 ? part : part.slice(0, split));
    const value = split === -1 ? '' : decodeFormComponent(part.slice(split + 1));
    if (RELEASE_ASSET_SAVE_SCALAR_FIELDS.includes(key)) continue;
    const bracket = FORM_KEY_FIRST_BRACKET.exec(key);
    const root = bracket ? key.slice(0, bracket.index) : key;
    if (root === '' && bracket) {
      // qs promotes a leading bracket group to the root: `[roles][1]` → roles.
      const promoted = bracket[0].slice(1, -1);
      if (RELEASE_ASSET_SAVE_INDEXED_FIELDS.includes(promoted)) fieldState(promoted).valid = false;
      unsupported = true;
      continue;
    }
    if (!RELEASE_ASSET_SAVE_INDEXED_FIELDS.includes(root)) {
      unsupported = true;
      continue;
    }
    const field = fieldState(root);
    const suffix = key.slice(root.length);
    if (suffix === '' || suffix === '[]') {
      field.forms.add('positional');
      field.positional.push(value);
      continue;
    }
    const index = /^\[([^[\]]*)]$/.exec(suffix)?.[1];
    if (index === undefined || !FORM_FIELD_INDEX.test(index) || field.indexed.has(Number(index))) {
      field.valid = false;
      continue;
    }
    field.forms.add('indexed');
    field.indexed.set(Number(index), value);
  }
  const fields = new Map();
  for (const [name, field] of state) {
    const valid = field.valid && field.forms.size <= 1;
    const entries = field.forms.has('indexed')
      ? [...field.indexed].sort((a, b) => a[0] - b[0])
      : field.positional.map((value, index) => [index, value]);
    fields.set(name, { valid, entries: valid ? entries : [] });
  }
  return { unsupported, fields };
}

/**
 * The index-preserving view of a Manage Assets Save request's indexed fields.
 * - URL-encoded with the retained raw body: the original indices
 *   (readRawIndexedFormFields), cross-checked against the parsed body so a
 *   field either both or neither see is refused.
 * - URL-encoded without it: indices cannot be recovered, so any indexed
 *   role/order carrier is unavailable (refused as an invalid format).
 * - Any other body (JSON keeps its explicit indices): null, the parsed body
 *   is read as before.
 * `unsupported` reports a raw field name outside the Save contract
 * (readRawIndexedFormFields); the whole request is then an invalid format.
 * @param {import('express').Request} req
 * @returns {null|{ available: boolean, unsupported: boolean, fields: Map<string, { valid: boolean, entries: Array<[number, string]> }> }}
 */
function readReleaseAssetSaveFields(req) {
  const raw = releaseAssetSaveRawBodies.get(req);
  if (typeof raw !== 'string') {
    return typeof req.is === 'function' && req.is('application/x-www-form-urlencoded')
      ? { available: false, unsupported: false, fields: new Map() }
      : null;
  }
  const { unsupported, fields } = readRawIndexedFormFields(raw);
  const body = req.body || {};
  for (const name of RELEASE_ASSET_SAVE_INDEXED_FIELDS) {
    if (fields.has(name) !== (body[name] !== undefined)) {
      fields.set(name, { valid: false, entries: [] });
    }
  }
  return { available: true, unsupported, fields };
}

/**
 * Whether a Manage Assets Save POST carries the form encoding the Save
 * contract reads: the parsed media type (type-is, parameters ignored, never a
 * substring match) is exactly application/x-www-form-urlencoded, and the
 * application urlencoded parser actually read this body (its verify hook
 * retained it, which it does only for a UTF-8 or undeclared charset). A
 * missing, malformed or other Content-Type, or a body that parser skipped, is
 * not a Save draft.
 * @param {import('express').Request} req
 * @returns {boolean}
 */
function isReleaseAssetSaveFormRequest(req) {
  return typeof releaseAssetSaveRawBodies.get(req) === 'string'
    && typeof req.is === 'function'
    && req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded';
}

function createUnsupportedReleaseAssetSaveMediaType() {
  const err = new Error('Unsupported asset selection request format.');
  err.status = 415;
  return err;
}

function readSubmittedRole(value) {
  return typeof value === 'string' && value.trim() !== '' ? value.trim().toLowerCase() : 'attachment';
}

/**
 * Read one entry of the legacy `sortOrder` field by index. A bare single value
 * (`sortOrder=12`) is the value at index 0 — never indexed character by
 * character. Returns undefined when the index is absent.
 * @param {unknown} container
 * @param {number} index
 */
function readIndexedSortOrder(container, index) {
  if (typeof container === 'string') return index === 0 ? container : undefined;
  if (container && typeof container === 'object' && Object.prototype.hasOwnProperty.call(container, index)) {
    return container[index];
  }
  return undefined;
}

/**
 * Read a submitted legacy sort order with the same boundary as the compact
 * `roleOrder` carrier (readCompactRoleOrder): a non-negative safe integer.
 * A missing or blank value keeps the established default of 0. Anything else
 * — negative, decimal, exponent, Infinity/NaN-like text, a value beyond
 * Number.MAX_SAFE_INTEGER, or a nested/repeated value — is invalid; it is
 * never rounded, clamped, truncated or replaced with 0, so a rejected draft
 * can always be carried faithfully by the retry form.
 * @param {unknown} value
 * @returns {number|null} the order, or null when invalid
 */
function readSubmittedSortOrder(value) {
  if (value === undefined) return 0;
  if (typeof value !== 'string') return null;
  const str = value.trim();
  if (str === '') return 0;
  if (!/^\d+$/.test(str)) return null;
  const num = Number(str);
  return Number.isSafeInteger(num) ? num : null;
}

const RELEASE_ASSET_INVALID_ORDER_MESSAGE = 'Invalid asset order. Each order must be a whole number from 0 to '
  + `${Number.MAX_SAFE_INTEGER}.`;

/**
 * Upper bound on compact `roleOrder` entries. Express's URL-encoded parser
 * admits at most 1,000 parameters, so a Save form carrying `_csrf`,
 * `roleOrder` and its `selectedAssetIds` can hold at most 998 members; the
 * bound only stops a single oversized field from carrying more keys than any
 * parseable membership could use.
 */
const RELEASE_ASSET_ROLE_ORDER_MAX_ENTRIES = 1000;

/**
 * Read the compact `roleOrder` carrier: one field holding a JSON array of
 * `[assetId, role, sortOrder]` triples (positive safe-integer ID, string role,
 * non-negative safe-integer order), in the keyed sequence. Returns ordered
 * `[index, assetId, role, sortOrder]` keys or null when the field is not
 * exactly one well-formed carrier within the entry bound.
 * @param {unknown} raw
 * @returns {Array<[number, number, string, number]>|null}
 */
function readCompactRoleOrder(raw) {
  if (typeof raw !== 'string' || raw === '') return null;
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!Array.isArray(parsed) || parsed.length > RELEASE_ASSET_ROLE_ORDER_MAX_ENTRIES) return null;
  const keys = [];
  for (const [index, entry] of parsed.entries()) {
    if (!Array.isArray(entry) || entry.length !== 3) return null;
    const [assetId, role, sortOrder] = entry;
    if (!Number.isSafeInteger(assetId) || assetId < 1) return null;
    if (typeof role !== 'string') return null;
    if (!Number.isSafeInteger(sortOrder) || sortOrder < 0) return null;
    keys.push([index, assetId, role, sortOrder]);
  }
  return keys;
}

/**
 * Serialize a rejected legacy draft for the retry form's compact `roleOrder`
 * carrier (see readCompactRoleOrder).
 * @param {Array<{ asset_id: number, role: string, sort_order: number }>} assets
 * @returns {string}
 */
function serializeCompactRoleOrder(assets) {
  return JSON.stringify(assets.map((entry) => [entry.asset_id, entry.role, entry.sort_order]));
}

/**
 * Parse a Manage Assets Save body into the submitted draft, without
 * validating it. Accepted shapes:
 *
 * 1. Membership only — `selectedAssetIds` (single or repeated). Roles and
 *    order of saved members stay server-owned.
 * 2. Legacy positional — `selectedAssetIds` plus `roles[i]` / `sortOrder[i]`
 *    paired by array position with `selectedAssetIds[i]` (older clients and
 *    direct integrations). A missing role/order defaults to attachment / 0;
 *    a present order that is not a non-negative safe integer makes the draft
 *    invalid (`invalidOrder`), see readSubmittedSortOrder.
 * 3. Legacy keyed — the same `roles[k]` / `sortOrder[k]` paired with
 *    `roleAssetIds[k]` instead of a position. The rejected-Save retry form
 *    renders a legacy draft this way because its `selectedAssetIds` come from
 *    hidden off-page inputs plus page checkboxes the live region re-orders and
 *    the user may toggle, so a positional pairing could silently move a role
 *    or order onto another asset. Entries follow the keyed sequence (each key
 *    consumes one matching selected occurrence); selected IDs without a key
 *    follow in submission order with the legacy defaults, and keys whose ID
 *    is no longer selected are ignored. Membership still comes only from
 *    `selectedAssetIds`.
 * 4. Compact keyed — the same keyed pairing carried by one `roleOrder` field
 *    (a JSON array of `[assetId, role, sortOrder]`; see readCompactRoleOrder).
 *    The rejected-Save retry form renders this so a large draft stays within
 *    the URL-encoded parameter limit (one field per member plus two, instead
 *    of four per member). It cannot be combined with `roles`, `sortOrder` or
 *    `roleAssetIds`; a mixed or malformed carrier is an invalid format.
 *
 * Indexed fields (2 and 3) pair by their ORIGINAL submitted index, read from
 * `indexedFields` (readReleaseAssetSaveFields) for a URL-encoded body: a
 * role/order at index k belongs only to the asset at index k, and a missing
 * role/order at k takes the defaults above. A value supplied at an index with
 * no asset (no `roleAssetIds[k]`, or no k-th selected ID in the positional
 * shape), or any field that cannot be read index-faithfully, is an invalid
 * format — never shifted onto another asset. Structural errors are reported
 * before order errors.
 *
 * @param {object} body
 * @param {ReturnType<typeof readReleaseAssetSaveFields>} [indexedFields]
 * @returns {{ valid: boolean, invalidOrder?: boolean, membershipOnly: boolean,
 *   entries: Array<{ assetId: number|null, role: string, sortOrder: number }> }}
 */
function readReleaseAssetSaveDraft(body = {}, indexedFields = null) {
  if (!indexedFields) return readParsedReleaseAssetSaveDraft(body);
  // A raw field name outside the Save contract (B-F2R6) is refused before
  // anything else: the parser may have dropped or relocated it, so neither
  // the parsed membership nor its absence can be trusted.
  if (indexedFields.unsupported) return { valid: false, membershipOnly: true, entries: [] };
  const normalized = normalizeSelectedAssetIds(body.selectedAssetIds);
  if (!normalized.valid) return { valid: false, membershipOnly: true, entries: [] };

  // The submitted membership is validated from its raw representation before
  // any format (membership-only, positional, keyed, compact) is chosen. The
  // parser can drop or reshape a malformed selected-ID field — e.g.
  // `selectedAssetIds[__proto__]=3` parses to an empty object — so a parsed
  // value alone never proves an intentional empty or partial selection. A
  // selected-ID field the raw reader rejects, or whose parsed IDs do not
  // match its raw entries one for one, is an invalid format. A request with
  // no selected-ID field at all, or a lone bare empty value, stays an
  // intentional clear.
  const rawSelected = indexedFields.fields.get('selectedAssetIds');
  if (rawSelected) {
    const expectedCount = body.selectedAssetIds === '' ? 0 : rawSelected.entries.length;
    if (!rawSelected.valid || normalized.ids.length !== expectedCount) {
      return { valid: false, membershipOnly: true, entries: [] };
    }
  }

  const hasExpandedRoleOrder = body.roles !== undefined
    || body.sortOrder !== undefined
    || body.roleAssetIds !== undefined;
  const hasCompactRoleOrder = body.roleOrder !== undefined;
  // Membership-only and compact drafts carry no indexed role/order field.
  if (!hasExpandedRoleOrder) return readParsedReleaseAssetSaveDraft(body);

  const membershipOnly = false;
  const invalidFormat = { valid: false, membershipOnly, entries: [] };
  if (hasCompactRoleOrder || !indexedFields.available) return invalidFormat;

  const field = (name) => indexedFields.fields.get(name);
  for (const name of ['roleAssetIds', 'roles']) {
    if (field(name) && !field(name).valid) return invalidFormat;
  }
  // A nested or repeated order is not a scalar order (B-F2R3 refusal).
  const invalidOrder = { valid: false, invalidOrder: true, membershipOnly, entries: [] };
  if (field('sortOrder') && !field('sortOrder').valid) return invalidOrder;
  const roles = new Map(field('roles')?.entries || []);
  const orders = new Map(field('sortOrder')?.entries || []);
  const selected = normalized.ids.map((rawAssetId) => parseStrictInt(rawAssetId));

  // [original index, asset ID] pairs the role/order fields are keyed by.
  let owners;
  if (field('roleAssetIds')) {
    owners = field('roleAssetIds').entries.map(([index, rawKeyId]) => [index, parseStrictInt(rawKeyId)]);
    if (owners.some(([, keyId]) => keyId === null)) return invalidFormat;
  } else {
    const submitted = field('selectedAssetIds');
    const positions = submitted ? submitted.entries : [];
    if ((submitted && !submitted.valid)
      || positions.length !== selected.length
      || positions.some(([, rawAssetId], i) => rawAssetId !== normalized.ids[i])) {
      return invalidFormat;
    }
    owners = positions.map(([index], i) => [index, selected[i]]);
  }
  const ownedIndices = new Set(owners.map(([index]) => index));
  for (const index of [...roles.keys(), ...orders.keys()]) {
    if (!ownedIndices.has(index)) return invalidFormat;
  }

  const paired = [];
  for (const [index, assetId] of owners) {
    const sortOrder = readSubmittedSortOrder(orders.get(index));
    if (sortOrder === null) return invalidOrder;
    paired.push({ assetId, role: readSubmittedRole(roles.get(index)), sortOrder });
  }
  return {
    valid: true,
    membershipOnly,
    entries: field('roleAssetIds') ? pairKeyedRoleOrder(selected, paired) : paired,
  };
}

/**
 * readReleaseAssetSaveDraft for a body whose indexed fields keep their
 * indices once parsed (JSON), and for drafts with no indexed role/order field.
 * @param {object} body
 */
function readParsedReleaseAssetSaveDraft(body = {}) {
  const normalized = normalizeSelectedAssetIds(body.selectedAssetIds);
  if (!normalized.valid) return { valid: false, membershipOnly: true, entries: [] };

  const hasExpandedRoleOrder = body.roles !== undefined
    || body.sortOrder !== undefined
    || body.roleAssetIds !== undefined;
  const hasCompactRoleOrder = body.roleOrder !== undefined;
  const membershipOnly = !hasExpandedRoleOrder && !hasCompactRoleOrder;
  const roles = body.roles || {};
  const selected = normalized.ids.map((rawAssetId) => parseStrictInt(rawAssetId));
  const invalidOrder = { valid: false, invalidOrder: true, membershipOnly, entries: [] };

  if (hasCompactRoleOrder) {
    const compact = hasExpandedRoleOrder ? null : readCompactRoleOrder(body.roleOrder);
    if (!compact) return { valid: false, membershipOnly, entries: [] };
    return {
      valid: true,
      membershipOnly,
      entries: pairKeyedRoleOrder(selected, compact.map(([, assetId, role, sortOrder]) => ({
        assetId,
        role: readSubmittedRole(role),
        sortOrder,
      }))),
    };
  }

  if (membershipOnly || body.roleAssetIds === undefined) {
    const entries = [];
    for (const [i, assetId] of selected.entries()) {
      const sortOrder = readSubmittedSortOrder(readIndexedSortOrder(body.sortOrder, i));
      if (sortOrder === null) return invalidOrder;
      entries.push({ assetId, role: readSubmittedRole(roles[i]), sortOrder });
    }
    return { valid: true, membershipOnly, entries };
  }

  const keys = readIndexedFormField(body.roleAssetIds);
  if (!keys) return { valid: false, membershipOnly, entries: [] };
  const keyed = [];
  for (const [index, rawKeyId] of keys) {
    const keyId = parseStrictInt(rawKeyId);
    if (keyId === null) return { valid: false, membershipOnly, entries: [] };
    const sortOrder = readSubmittedSortOrder(readIndexedSortOrder(body.sortOrder, index));
    if (sortOrder === null) return invalidOrder;
    keyed.push({ assetId: keyId, role: readSubmittedRole(roles[index]), sortOrder });
  }
  return { valid: true, membershipOnly, entries: pairKeyedRoleOrder(selected, keyed) };
}

/**
 * Pair keyed role/order entries with the submitted membership: entries follow
 * the keyed sequence, each consuming one matching selected occurrence; keys
 * whose ID is not (or no longer) selected are ignored; selected IDs without a
 * key follow in submission order as attachment / 0.
 * @param {Array<number|null>} selected
 * @param {Array<{ assetId: number, role: string, sortOrder: number }>} keyed
 */
function pairKeyedRoleOrder(selected, keyed) {
  const consumed = new Array(selected.length).fill(false);
  const entries = [];
  for (const entry of keyed) {
    const position = selected.findIndex((assetId, i) => !consumed[i] && assetId === entry.assetId);
    if (position === -1) continue;
    consumed[position] = true;
    entries.push(entry);
  }
  selected.forEach((assetId, i) => {
    if (!consumed[i]) entries.push({ assetId, role: 'attachment', sortOrder: 0 });
  });
  return entries;
}

/**
 * Build a releaseAssets-shaped array from the raw form body.
 * Used on validation failure so the form can re-render the user's actual input
 * rather than the persisted selections from the database.
 *
 * Each entry has the fields the template reads: asset_id, role, sort_order,
 * in the same sequence the Save handler validated. Invalid asset IDs are
 * skipped (the route will have already errored on them). `legacy` reports
 * whether the draft carried explicit roles/order.
 *
 * `recoverable` is false when the submitted draft cannot be reconstructed:
 * its shape or role/order carrier is unreadable, or a nonempty submitted
 * membership has no readable asset ID left. An empty draft in its place would
 * be indistinguishable from an intentional clear, so the caller must not
 * offer it as an editable Save form.
 */
function buildSubmittedReleaseAssets(req) {
  const draft = readReleaseAssetSaveDraft(req.body, readReleaseAssetSaveFields(req));
  if (!draft.valid) return { recoverable: false, legacy: false, assets: [] };
  const assets = draft.entries
    .filter((entry) => entry.assetId !== null)
    .map((entry) => ({ asset_id: entry.assetId, role: entry.role, sort_order: entry.sortOrder }));
  return {
    recoverable: draft.entries.length === 0 || assets.length > 0,
    legacy: !draft.membershipOnly,
    assets,
  };
}

const SUBMITTED_ROLE_DISPLAY_LIMIT = 40;

/**
 * Describe the Save validator's per-selection errors
 * (`selections[i].role`, `selections[i].assetId`, `selections[i].sortOrder`)
 * for the visible error summary. Each names the submitted asset by ID only —
 * never by project metadata — and quotes a rejected role as submitted
 * (shortened); the template escapes every message.
 * @param {object} errors
 * @param {Array<{ asset_id: number, role: string }>} submittedAssets
 * @returns {string[]}
 */
function describeReleaseAssetSelectionErrors(errors, submittedAssets) {
  const messages = [];
  for (const [key, message] of Object.entries(errors || {})) {
    const match = /^selections\[(\d+)\]\.(role|assetId|sortOrder)$/.exec(key);
    if (!match || typeof message !== 'string') continue;
    const entry = submittedAssets[Number(match[1])];
    const subject = entry ? `Asset ${entry.asset_id}` : `Selection ${Number(match[1]) + 1}`;
    if (match[2] === 'role' && entry) {
      const role = entry.role.length > SUBMITTED_ROLE_DISPLAY_LIMIT
        ? `${entry.role.slice(0, SUBMITTED_ROLE_DISPLAY_LIMIT)}…`
        : entry.role;
      messages.push(`${subject} has an invalid role "${role}". ${message}`);
    } else {
      messages.push(`${subject}: ${message}`);
    }
  }
  return messages;
}

/**
 * Parse a published-date form value.
 * Returns null for missing/empty input (so the caller can fall back), or the
 * trimmed string when present. Validation of the date format itself is left to
 * the service layer so the same rules apply regardless of entry point.
 */
function parsePublishedDateInput(value) {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  return trimmed === '' ? null : trimmed;
}

function createNotFound() {
  const err = new Error('Not found');
  err.status = 404;
  return err;
}

/**
 * Build a pagination URL function for the asset-management GET page.
 * Always targets /releases/:id/assets regardless of the current req.path
 * (which may be a POST mutation endpoint).
 *
 * @param {number} releaseId
 * @param {object} baseQuery - allow-listed candidate query parameters
 * @returns {function} pageUrl(overrides) -> string
 */
function buildAssetPageUrl(releaseId, baseQuery) {
  const basePath = `/releases/${releaseId}/assets`;
  return function pageUrl(overrides) {
    const query = { ...baseQuery };
    if (overrides.view !== undefined) {
      delete query.page;
    }
    for (const [key, value] of Object.entries(overrides)) {
      if (value === undefined || value === null || value === '' || (key === 'page' && value == 1)) {
        delete query[key];
      } else if (key === 'view' && value === RELEASE_ASSET_DEFAULT_VIEW) {
        delete query[key];
      } else {
        query[key] = String(value);
      }
    }
    const search = new URLSearchParams(query).toString();
    return search ? `${basePath}?${search}` : basePath;
  };
}

/**
 * Build a redirect URL for the asset-management GET page that preserves
 * normalized candidate filter and explicit view state. Only allow-listed
 * parameters are included: search, extension, category, selection, page,
 * pageSize, view.
 *
 * page is omitted when it is 1 (the default).
 * Unknown parameters and invalid values are stripped.
 *
 * @param {number} releaseId
 * @param {object} viewModel - normalized release asset page model
 * @param {object} [rawQuery]
 * @returns {string}
 */
function buildAssetRedirectUrl(releaseId, viewModel, rawQuery = {}) {
  const query = buildReleaseAssetPageQuery(viewModel, rawQuery);
  const search = new URLSearchParams(query).toString();
  return search ? `/releases/${releaseId}/assets?${search}` : `/releases/${releaseId}/assets`;
}

function buildReleaseAssetActionUrl(releaseId, viewModel, rawQuery, assetId, action) {
  const query = buildReleaseAssetPageQuery(viewModel, rawQuery);
  const search = new URLSearchParams(query).toString();
  const path = `/releases/${releaseId}/assets/${assetId}/${action}`;
  return search ? `${path}?${search}` : path;
}

function buildPageUrl(req, baseQuery = req.query) {
  // Use req.baseUrl + req.path to get the full path for pagination URLs.
  // req.path is relative to the router mount point, so we need baseUrl. When
  // req.path is '/', strip the trailing slash.
  const rawPath = req.baseUrl + req.path;
  const cleanPath = rawPath.length > 1 && rawPath.endsWith('/') ? rawPath.slice(0, -1) : rawPath;
  return function pageUrl(overrides) {
    const query = { ...baseQuery };

    // When switching views, clear page state — pagination is view-specific
    if (overrides.view !== undefined) {
      delete query.page;
    }

    for (const [key, value] of Object.entries(overrides)) {
      if (value === undefined || value === null || value === '' || (key === 'page' && value == 1)) {
        delete query[key];
      } else {
        query[key] = Array.isArray(value) ? value.map(String) : String(value);
      }
    }
    const search = toRepeatedSearchParams(query).toString();
    return search ? `${cleanPath}?${search}` : cleanPath;
  };
}

/**
 * Serialize a query object whose values are scalars or arrays. Arrays become
 * repeated parameters (`project=7&project=12`), never String(array); scalar
 * values serialize exactly as `new URLSearchParams(object)` would, so legacy
 * scalar callers (Calendar) keep byte-identical URLs.
 *
 * @param {Record<string, unknown>} query
 * @returns {URLSearchParams}
 */
function toRepeatedSearchParams(query) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (Array.isArray(value)) {
      for (const entry of value) params.append(key, String(entry));
    } else {
      params.append(key, String(value));
    }
  }
  return params;
}

/**
 * Build the render-ready Category disclosure option model for the release
 * asset-management page. Each project category carries its whole-project
 * asset count (present + missing, independent of the active filters),
 * matching the project asset browser's navigation semantics.
 *
 * @param {Array} categories - project-owned category rows
 * @param {{ byCategoryId?: Object<number, number>, totalCount?: number, uncategorizedCount?: number }} [categoryNavigation]
 * @returns {Array<{ id: number, displayName: string, assetCount: number }>}
 */
function buildCategoryFilterOptions(categories, categoryNavigation = {}) {
  const byCategoryId = categoryNavigation && typeof categoryNavigation.byCategoryId === 'object'
    ? categoryNavigation.byCategoryId
    : {};
  return (Array.isArray(categories) ? categories : []).map((category) => ({
    id: category.id,
    displayName: category.display_name,
    assetCount: byCategoryId[category.id] || 0,
  }));
}
