import express from 'express';
import { ProjectNotFoundError } from '../services/project-service.js';
import { AssetCategoryNotFoundError } from '../services/asset-category-service.js';
import {
  AssetCategoryValidationError,
  parseEnabledField,
} from '../services/asset-category-validation.js';
import { buildProjectAssetBrowserPreferenceModel } from '../services/asset-browser-preference-presenter.js';
import { isProjectArchived } from '../services/project-state.js';
import { extractCreationTicket, separateCreationTransport } from '../middleware/creation-operation-transport.js';
import { runNativeCreationDelivery, sendCreationDisposition } from './creation-operations.js';
import { refusesAuthority } from '../native/request-authority.js';
import {
  NativeCategoryOutcomeError,
  ProjectArchivedError,
  ProjectAssetCategoryError,
} from '../services/native-category-management.js';
import {
  RELEASE_CATEGORY_CREATE_OPERATION,
  releaseCategoryCreationScope,
} from '../services/release-creation-operations.js';
import {
  PROJECT_DISABLED_CATEGORY_CREATE_OPERATION,
  projectDisabledCategoryCreationScope,
} from '../services/project-asset-category-creation-operations.js';
import {
  PROJECT_ASSET_CATEGORY_NOTICES,
  buildAssetsRedirectUrl,
  buildProjectAssetCategoryManagementModel,
  createNotFound,
  getPageDefaultsService,
  isEnhancedAssetRequest,
  parseId,
  readProjectAssetsReturnQuery,
  renderProjectAssetsPage,
  resolveProjectAssetCategoryNotice,
} from './project-assets-shared.js';
import { asyncRoute } from './async-route.js';

const notAuthorized = () => Object.assign(
  new Error('Your session is no longer authorized to change this category. Nothing was changed.'), { status: 403 },
);

/**
 * The categories of an existing project, which CreatorCrate Core manages
 * (`projectAssetCategoryService`, services/native-category-management.js):
 * these handlers parse the request, await Core's outcome and present it, and a
 * failure is presented as it is, with nothing to retry it through.
 */
export function createProjectAssetCategoryManagementRouter({
  appName,
  projectService,
  workflowQueryService,
  releaseService,
  projectAssetCategoryService,
  assetBrowserPreferenceService,
  catalogueChanges,
  creationOperationOrchestrator = null,
} = {}) {
  if (!assetBrowserPreferenceService || typeof assetBrowserPreferenceService.resolveEffectiveCategory !== 'function') {
    throw new Error('createProjectAssetCategoryManagementRouter requires an assetBrowserPreferenceService dependency.');
  }
  if (typeof projectAssetCategoryService?.list !== 'function' || typeof projectAssetCategoryService.rename !== 'function') {
    throw new Error('createProjectAssetCategoryManagementRouter requires a projectAssetCategoryService dependency.');
  }

  const router = express.Router({ mergeParams: true });
async function loadCategoryProject(req, next) {
  const projectId = parseId(req.params.projectId);
  if (projectId === null) {
    next(createNotFound());
    return null;
  }
  const project = await projectService.find(projectId);
  if (!project) {
    next(createNotFound());
    return null;
  }
  return project;
}

function readCategoryAssetsContext(req, projectId) {
  if (typeof req.body?.returnTo === 'string') {
    return readProjectAssetsReturnQuery(req, projectId);
  }
  return req.body && typeof req.body === 'object' ? req.body : {};
}

// Reads the catalogue, so it can fail on its own. A handler builds the redirect
// of a committed change outside the try of that change: the failure then
// reaches the error handler instead of being told as the change's.
async function buildCategoryAssetsRedirect(req, projectId, notice) {
  return await buildAssetsRedirectUrl(
    workflowQueryService,
    projectId,
    readCategoryAssetsContext(req, projectId),
    { manage_categories: '1', notice },
    getPageDefaultsService(req),
  );
}

function renderCategoryAssetsPage(req, res, next, project, {
  status = 200,
  notice = null,
  addValues = { enabled: true },
  addErrors = {},
  nameEdit = null,
  preferenceSubmittedValue,
  preferenceError = null,
  enabledControl = null,
} = {}) {
  return renderProjectAssetsPage(req, res, {
    appName,
    projectService,
    workflowQueryService,
    assetBrowserPreferenceService,
    projectAssetCategoryService,
    projectId: project.id,
    status,
    rawQuery: readCategoryAssetsContext(req, project.id),
    categoryManagementDialogOpen: true,
    categoryManagementNotice: notice,
    categoryManagementAddValues: addValues,
    categoryManagementAddErrors: addErrors,
    categoryManagementNameEdit: nameEdit,
    categoryManagementPreferenceSubmittedValue: preferenceSubmittedValue,
    categoryManagementPreferenceError: preferenceError,
    categoryManagementEnabledControl: enabledControl,
    allowSavedDefaultsRedirect: false,
    next,
  }).catch(next);
}

// The server-rendered Manage Categories dialog body, as the enhanced answers
// carry it. `callback(error, html)`; a model failure is reported the same way.
async function renderCategoryManagementFragment(req, res, project, {
  notice = null,
  addValues = { enabled: true },
  addErrors = {},
  nameEdit = null,
  preferenceSubmittedValue,
  preferenceError = null,
  enabledControl = null,
} = {}, callback) {
  let categoryManagement;
  let categoryManagementReturnUrl;
  try {
    categoryManagement = await buildProjectAssetCategoryManagementModel({
      projectId: project.id,
      projectAssetCategoryService,
      assetBrowserPreferenceService,
      notice,
      addValues,
      addErrors,
      nameEdit,
      preferenceSubmittedValue,
      preferenceError,
      enabledControl,
    });
    categoryManagementReturnUrl = await buildAssetsRedirectUrl(
      workflowQueryService,
      project.id,
      readCategoryAssetsContext(req, project.id),
      {},
      getPageDefaultsService(req),
    );
  } catch (err) {
    return callback(err);
  }

  return res.render('partials/project-asset-category-management.njk', {
    project,
    isArchived: isProjectArchived(project),
    categoryManagement,
    categoryManagementReturnUrl,
    _csrf: res.locals._csrf,
  }, callback);
}

async function sendEnhancedCategoryManagementResponse(req, res, next, project, {
  status = 200,
  message,
  notice = null,
  addValues = { enabled: true },
  addErrors = {},
  nameEdit = null,
  preferenceSubmittedValue,
  preferenceError = null,
  enabledControl = null,
  errors,
  values,
  categoryId,
  focus,
  native,
} = {}) {
  return await renderCategoryManagementFragment(req, res, project, {
    notice,
    addValues,
    addErrors,
    nameEdit,
    preferenceSubmittedValue,
    preferenceError,
    enabledControl,
  }, (renderError, html) => {
    if (renderError) return next(renderError);

    const response = {
      status: status >= 400 ? 'error' : 'success',
      message,
      html,
    };
    if (errors) response.errors = errors;
    if (values) response.values = values;
    if (categoryId !== undefined) response.categoryId = categoryId;
    if (focus !== undefined) response.focus = focus;
    if (native) response.native = native;
    return res.status(status).json(response);
  });
}

// The existing notice of a native outcome that is neither a success nor an
// existing refusal (services/native-category-management.js).
function nativeOutcomeNotice(err) {
  return resolveProjectAssetCategoryNotice(err.notice) ?? resolveProjectAssetCategoryNotice('category_outcome_unknown');
}

function nativeOutcomeText(err) {
  return (PROJECT_ASSET_CATEGORY_NOTICES[err.notice] ?? PROJECT_ASSET_CATEGORY_NOTICES.category_outcome_unknown).text;
}

// The page that would show such an outcome is read from Core, and what loses a
// change's answer is mostly the end of its session, with which that read fails
// as well. The outcome is then told by itself, never replaced by the read's.
function tellNativeOutcome(req, res, err) {
  const message = nativeOutcomeText(err);
  if (!isEnhancedAssetRequest(req)) return res.status(err.status).render('error.njk', { status: err.status, message });
  return res.status(err.status).json({ status: 'error', message, ...(err.outcome ? { native: err.outcome } : {}) });
}

async function redirectNativeOutcome(req, res, project, err) {
  let location;
  try {
    location = await buildCategoryAssetsRedirect(req, project.id, err.notice);
  } catch {
    return tellNativeOutcome(req, res, err);
  }
  return res.redirect(location);
}

router.post('/:projectId/asset-categories/default', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;

  const submittedValue = typeof req.body?.defaultCategory === 'string' ? req.body.defaultCategory : '';
  const enhanced = isEnhancedAssetRequest(req);

  // A refusal only: Core decides the archived state again in its own transaction.
  const refuseArchived = () => {
    if (enhanced) {
      return res.status(409).json({
        status: 'error',
        message: 'This project is archived and cannot be modified.',
      });
    }
    return renderCategoryAssetsPage(req, res, next, project, { status: 409 });
  };
  if (isProjectArchived(project)) return refuseArchived();

  try {
    await projectAssetCategoryService.setProjectPreference(project.id, submittedValue);
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof AssetCategoryValidationError) {
      if (enhanced) {
        return res.status(422).json({
          status: 'error',
          message: 'Project asset browser default could not be saved.',
          errors: err.errors || {},
          values: { defaultCategory: submittedValue },
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        preferenceSubmittedValue: submittedValue,
        preferenceError: err,
      });
    }
    if (err instanceof ProjectNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) return refuseArchived();
    if (err instanceof NativeCategoryOutcomeError) {
      if (enhanced) return tellNativeOutcome(req, res, err);
      return renderCategoryAssetsPage(req, res, () => tellNativeOutcome(req, res, err), project, { status: err.status, notice: nativeOutcomeNotice(err) });
    }
    if (enhanced) {
      return res.status(500).json({
        status: 'error',
        message: 'Could not save the project asset browser default. The previous setting was kept.',
      });
    }
    return next(err);
  }
  // Saved: a read that fails from here on is no failure to save.
  if (enhanced) {
    const preference = await buildProjectAssetBrowserPreferenceModel({
      projectId: project.id,
      preferenceService: assetBrowserPreferenceService,
      categories: await projectAssetCategoryService.list(project.id),
    });
    return res.json({
      status: 'success',
      message: PROJECT_ASSET_CATEGORY_NOTICES.project_default_saved.text,
      values: { defaultCategory: preference.storedValue },
      fallbackExplanation: preference.fallbackExplanation,
    });
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'project_default_saved'));
}));



// Keyed disabled-category creation (projects.asset-category.disabled.create,
// project-asset-category-creation-operations.js). JSON only: the scripted
// Manage Categories Add form is the one keyed caller, and only while its
// Enabled switch is off (an enabled category creates its directory and stays
// the unkeyed code below). The type requires a key: an unkeyed disabled Add
// is answered 428 CREATION_KEY_REQUIRED before any domain work. The category, its identity row and the receipt
// commit together; a same-ticket retry replays the original (also after the
// Project's storage became unavailable) instead of reporting a slug conflict.
// Eligibility is decided at execution, so a replay is independent of the
// current state. Every keyed answer is the shared typed contract plus the
// existing enhanced fields where they apply: a committed delivery (first or
// replayed) carries the refreshed dialog body (`html`), `message`,
// `categoryId` and `focus`, as the unkeyed enhanced success always did; a
// refusal with field messages carries `errors` and the dialog body rendered
// with the draft and those errors. Every other outcome carries no body, so
// the client keeps the draft on its recovery panel. The activity is recorded
// once, after the delivery that itself committed.
function disabledCategoryCreationPresentation(req) {
  return (disposition) => {
    if (disposition.disposition === 'committed') {
      if (disposition.result?.state !== 'available') return null;
      const created = disposition.result.result;
      return {
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_added.text,
        created,
        categoryId: created.id,
        focus: 'add-displayName',
      };
    }
    if (disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') {
      const fields = disposition.fields && typeof disposition.fields === 'object' ? { ...disposition.fields } : null;
      if (!fields || Object.keys(fields).length === 0) return null;
      return {
        message: 'Could not add the category. Fix the fields below and try again.',
        errors: fields,
        values: {
          displayName: req.body?.displayName,
          directorySlug: req.body?.directorySlug,
          enabled: false,
        },
        focus: fields.directorySlug && !fields.displayName ? 'add-directorySlug' : 'add-displayName',
      };
    }
    return null;
  };
}

// The dialog body a keyed JSON answer carries (see above), rendered after the
// delivery committed or was refused. A rendering failure only loses the body:
// the typed answer is always sent.
async function withDisabledCategoryManagementBody(req, res, projectId, body, send) {
  const kind = body?.creation?.disposition;
  let options = null;
  if (kind === 'committed' && body.created) {
    options = {};
  } else if ((kind === 'rejected' || kind === 'input-invalid') && body.errors) {
    options = { addValues: body.values, addErrors: body.errors };
  } else if (kind === 'rejected' && body.creation.outcomeCode === 'PROJECT_ARCHIVED') {
    options = { notice: resolveProjectAssetCategoryNotice('category_archived') };
  }
  let project = null;
  try {
    project = options ? await projectService.find(projectId) : null;
  } catch {
    project = null;
  }
  if (!project) return send(body);
  return await renderCategoryManagementFragment(req, res, project, options, (renderError, html) => (
    send(renderError || typeof html !== 'string' ? body : { ...body, html })
  ));
}

function deliverDisabledCategoryCreation(req, res, next, projectId) {
  if (!creationOperationOrchestrator) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
  const sendJson = res.json.bind(res);
  res.json = async (body) => {
    res.json = sendJson;
    try {
      await withDisabledCategoryManagementBody(req, res, projectId, body, sendJson);
    } catch {
      if (!res.headersSent) sendJson(body);
    }
    return res;
  };
  const delivery = {
    orchestrator: creationOperationOrchestrator,
    req,
    res,
    operationType: PROJECT_DISABLED_CATEGORY_CREATE_OPERATION,
    scope: projectDisabledCategoryCreationScope(projectId),
    input: separateCreationTransport(req.body || {}),
    presentation: disabledCategoryCreationPresentation(req),
    afterDelivery: (disposition) => {
      if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
      if (disposition.result?.state !== 'available') return;
      projectAssetCategoryService.recordCreated(projectId, disposition.result.result);
    },
  };
  const failed = (error) => {
    res.json = sendJson;
    return next(error);
  };
  // Core admits and completes the type in two transactions of its own.
  return runNativeCreationDelivery({
    ...delivery,
    deliverNatively: (verified, { ticket }) => projectAssetCategoryService.createDisabled(projectId, verified, { ticket }),
  }).catch(failed);
}

// An unkeyed Add whose parsed Enabled value is off. It never reaches the
// domain: a disabled category is created only through its keyed type.
function refuseUnkeyedDisabledCategory(req, res, project, enhanced) {
  const disposition = creationOperationOrchestrator ? 'key-required' : 'unavailable';
  return sendCreationDisposition(req, res, { disposition }, {
    native: enhanced ? null : { fallbackLocation: `/projects/${project.id}/assets` },
  });
}

// Every request carrying a creation ticket (valid or not) is delivered as
// the keyed type, so a bad ticket never falls through to the unkeyed add.
// Without one, only an enabled category (the Enabled value, omitted meaning
// enabled) runs the code below: Core creates its directory with it, which no
// creation transaction covers.
router.post('/:projectId/asset-categories', asyncRoute(async (req, res, next) => {
  if (extractCreationTicket(req).present) {
    const projectId = parseId(req.params.projectId);
    if (projectId === null) return next(createNotFound());
    return deliverDisabledCategoryCreation(req, res, next, projectId);
  }
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const enhanced = isEnhancedAssetRequest(req);

  const addValues = {
    displayName: req.body?.displayName,
    directorySlug: req.body?.directorySlug,
    enabled: true,
  };

  try {
    addValues.enabled = parseEnabledField(req.body?.enabled, { defaultValue: true });
    if (!addValues.enabled) return refuseUnkeyedDisabledCategory(req, res, project, enhanced);
    const input = { displayName: req.body?.displayName, directorySlug: req.body?.directorySlug };
    const { categoryId: addedCategoryId } = await projectAssetCategoryService.add(project.id, input);
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_added.text,
        categoryId: addedCategoryId,
        focus: 'add-displayName',
      });
    }
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof ProjectNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_archived.text,
          notice: resolveProjectAssetCategoryNotice('category_archived'),
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof AssetCategoryValidationError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 422,
          message: 'Could not add the category. Fix the fields below and try again.',
          addValues,
          addErrors: err.errors,
          errors: err.errors,
          values: addValues,
          focus: 'add-displayName',
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, { status: 422, addValues, addErrors: err.errors });
    }
    if (err instanceof ProjectAssetCategoryError && err.code === 'DIRECTORY_IN_USE') {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_directory_in_use.text,
          notice: resolveProjectAssetCategoryNotice('category_directory_in_use'),
          addValues,
          values: addValues,
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        addValues,
        notice: resolveProjectAssetCategoryNotice('category_directory_in_use'),
      });
    }
    if (err instanceof ProjectAssetCategoryError && err.code === 'SLUG_CONFLICT') {
      const addErrors = { directorySlug: 'A category with this directory slug already exists in this project.' };
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 422,
          message: 'Could not add the category. Fix the fields below and try again.',
          addValues,
          addErrors,
          errors: addErrors,
          values: addValues,
          focus: 'add-directorySlug',
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        addValues,
        addErrors,
      });
    }
    if (err instanceof ProjectAssetCategoryError && err.code === 'DESTINATION_OCCUPIED') {
      const addErrors = { directorySlug: 'That directory slug conflicts with an existing item in the project folder.' };
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 422,
          message: 'Could not add the category. Fix the fields below and try again.',
          addValues,
          addErrors,
          errors: addErrors,
          values: addValues,
          focus: 'add-directorySlug',
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        addValues,
        addErrors,
      });
    }
    if (err instanceof NativeCategoryOutcomeError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, () => tellNativeOutcome(req, res, err), project, {
          status: err.status,
          message: nativeOutcomeText(err),
          notice: nativeOutcomeNotice(err),
          addValues,
          values: addValues,
          focus: 'add-displayName',
          native: err.outcome,
        });
      }
      return renderCategoryAssetsPage(req, res, () => tellNativeOutcome(req, res, err), project, {
        status: err.status,
        addValues,
        notice: nativeOutcomeNotice(err),
      });
    }
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        status: 500,
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_mutation_failed.text,
        notice: resolveProjectAssetCategoryNotice('category_mutation_failed'),
        addValues,
        focus: 'add-displayName',
      });
    }
    return renderCategoryAssetsPage(req, res, next, project, {
      status: 500,
      addValues,
      notice: resolveProjectAssetCategoryNotice('category_mutation_failed'),
    });
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_added'));
}));

// Registered before the '/:categoryId/...' routes below so the literal
// "reorder" segment is never captured as a dynamic category ID.
router.post('/:projectId/asset-categories/reorder', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  // A refusal only: Core decides the archived state again in its own transaction.
  if (isProjectArchived(project)) {
    return renderCategoryAssetsPage(req, res, next, project, {
      status: 409,
      notice: resolveProjectAssetCategoryNotice('category_archived'),
    });
  }

  try {
    // Core checks the complete set (duplicate, foreign, missing and stale ids)
    // against the membership it reads.
    await projectAssetCategoryService.reorder(project.id, parseOrderedCategoryIds(req.body?.orderedCategoryIds));
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof NativeCategoryOutcomeError) return await redirectNativeOutcome(req, res, project, err);
    if (err instanceof ProjectNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof AssetCategoryValidationError) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        notice: resolveProjectAssetCategoryNotice('category_reorder_invalid'),
      });
    }
    return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_reorder_failed'));
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_reordered'));
}));

// ID-06.3 — keyed category Release creation (releases.category-release.create,
// release-creation-operations.js). Tickets are required: no rendered or
// scripted caller of this route exists. The Release, its attachments, its
// identity row and the receipt commit together; a same-ticket retry replays
// the original Release (also after the category's membership changed) and
// redirects to its Manage Release Assets page again. The activity is
// recorded once, after the delivery that itself committed.
function categoryReleaseRefusal(req, res, next, project, disposition) {
  if (disposition.disposition !== 'rejected') return undefined;
  if (disposition.outcomeCode === 'PROJECT_ARCHIVED') {
    return renderCategoryAssetsPage(req, res, next, project, {
      status: 409,
      notice: resolveProjectAssetCategoryNotice('category_archived'),
    });
  }
  if (disposition.outcomeCode === 'PROJECT_NOT_FOUND' || disposition.outcomeCode === 'CATEGORY_NOT_FOUND') {
    next(createNotFound());
    return true;
  }
  return undefined;
}

router.post('/:projectId/asset-categories/:categoryId/create-release', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const categoryId = parseId(req.params.categoryId);
  if (categoryId === null) return next(createNotFound());
  const json = req.accepts(['html', 'json']) === 'json';

  // Without a ticket, the existing validation answers first (missing or
  // foreign category 404, archived Project 409); a valid unkeyed request is
  // then refused (428) by the shared delivery below, never executed. With a
  // ticket, eligibility is decided at execution so a replay is independent
  // of the current state.
  if (!extractCreationTicket(req).present) {
    let owned;
    try {
      owned = (await projectAssetCategoryService.list(project.id)).some((category) => category.id === categoryId);
    } catch (err) {
      if (err instanceof ProjectNotFoundError) return next(createNotFound());
      return next(err);
    }
    if (!owned) return next(createNotFound());
    if (isProjectArchived(project)) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
  }

  if (!creationOperationOrchestrator) {
    return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native: json ? null : {} });
  }
  return runNativeCreationDelivery({
    orchestrator: creationOperationOrchestrator,
    req,
    res,
    operationType: RELEASE_CATEGORY_CREATE_OPERATION,
    scope: releaseCategoryCreationScope(project.id, categoryId),
    input: separateCreationTransport(req.body || {}),
    native: json ? null : {
      fallbackLocation: `/projects/${project.id}/assets`,
      render: (disposition) => categoryReleaseRefusal(req, res, next, project, disposition),
    },
    afterDelivery: (disposition) => {
      if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
      if (disposition.result?.state !== 'available') return;
      const release = disposition.result.result;
      releaseService.recordReleaseCreatedActivity(release, { assetCount: release.assetCount });
    },
    deliverNatively: (delivered, request) => catalogueChanges.create(delivered, request),
  });
}));

router.post('/:projectId/asset-categories/:categoryId/name', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const categoryId = parseId(req.params.categoryId);
  if (categoryId === null) return next(createNotFound());
  const enhanced = isEnhancedAssetRequest(req);

  const nameValues = { displayName: req.body?.displayName };

  try {
    await projectAssetCategoryService.rename(project.id, categoryId, req.body?.displayName);
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_name_updated.text,
        categoryId,
        focus: `name-${categoryId}`,
      });
    }
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof ProjectNotFoundError || err instanceof AssetCategoryNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_archived.text,
          notice: resolveProjectAssetCategoryNotice('category_archived'),
          categoryId,
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof AssetCategoryValidationError) {
      const nameEdit = { categoryId, values: nameValues, errors: err.errors };
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 422,
          message: 'Could not update the display name. Fix the field below and try again.',
          nameEdit,
          errors: err.errors,
          values: nameValues,
          categoryId,
          focus: `name-${categoryId}`,
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        nameEdit,
      });
    }
    if (err instanceof NativeCategoryOutcomeError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, () => tellNativeOutcome(req, res, err), project, {
          status: err.status,
          message: nativeOutcomeText(err),
          notice: nativeOutcomeNotice(err),
          categoryId,
          native: err.outcome,
        });
      }
      return renderCategoryAssetsPage(req, res, () => tellNativeOutcome(req, res, err), project, { status: err.status, notice: nativeOutcomeNotice(err) });
    }
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        status: 500,
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_mutation_failed.text,
        notice: resolveProjectAssetCategoryNotice('category_mutation_failed'),
        categoryId,
      });
    }
    return renderCategoryAssetsPage(req, res, next, project, {
      status: 500,
      notice: resolveProjectAssetCategoryNotice('category_mutation_failed'),
    });
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_name_updated'));
}));

async function handleSetCategoryEnabled(req, res, next, enabled, { project, categoryId }) {
  try {
    // An enablement accepts an existing valid directory or creates a missing
    // one; a disablement keeps the directory and what is in it.
    if (enabled) await projectAssetCategoryService.enable(project.id, categoryId);
    else await projectAssetCategoryService.disable(project.id, categoryId);
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof NativeCategoryOutcomeError) return await redirectNativeOutcome(req, res, project, err);
    if (err instanceof ProjectNotFoundError || err instanceof AssetCategoryNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof ProjectAssetCategoryError && err.code === 'DIRECTORY_IN_USE') {
      return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_directory_in_use'));
    }
    // Only an enablement reaches for the directory that notice names.
    return res.redirect(await buildCategoryAssetsRedirect(req, project.id, enabled ? 'category_enable_failed' : 'category_mutation_failed'));
  }
  const notice = enabled ? 'category_enabled' : 'category_disabled';
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, notice));
}

router.post('/:projectId/asset-categories/:categoryId/enabled', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const categoryId = parseId(req.params.categoryId);
  if (categoryId === null) return next(createNotFound());

  let enabled;
  try {
    enabled = parseEnabledField(req.body?.enabled);
  } catch (err) {
    if (err instanceof AssetCategoryValidationError) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 422,
        enabledControl: {
          categoryId,
          submitted: null,
          errorMessage: err.errors.enabled || err.message,
        },
      });
    }
    return next(err);
  }

  return handleSetCategoryEnabled(req, res, next, enabled, { project, categoryId });
}));

// Core moves the category one place in the order its own transaction reads, so
// an intervening change is never overwritten by a stale snapshot. An uncertain
// move is never repeated.
async function handleMoveCategory(req, res, next, direction) {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const categoryId = parseId(req.params.categoryId);
  if (categoryId === null) return next(createNotFound());
  try {
    await projectAssetCategoryService.move(project.id, categoryId, direction);
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof ProjectNotFoundError || err instanceof AssetCategoryNotFoundError) return next(createNotFound());
    if (err instanceof ProjectArchivedError) {
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof NativeCategoryOutcomeError) return await redirectNativeOutcome(req, res, project, err);
    return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_reorder_failed'));
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_reordered'));
}

router.post('/:projectId/asset-categories/:categoryId/move-up', asyncRoute(async (req, res, next) => (
  await handleMoveCategory(req, res, next, 'up')
)));
router.post('/:projectId/asset-categories/:categoryId/move-down', asyncRoute(async (req, res, next) => (
  await handleMoveCategory(req, res, next, 'down')
)));

router.post('/:projectId/asset-categories/:categoryId/delete', asyncRoute(async (req, res, next) => {
  const project = await loadCategoryProject(req, next);
  if (!project) return;
  const categoryId = parseId(req.params.categoryId);
  if (categoryId === null) return next(createNotFound());
  const enhanced = isEnhancedAssetRequest(req);

  try {
    await projectAssetCategoryService.delete(project.id, categoryId);
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_deleted.text,
        categoryId,
      });
    }
  } catch (err) {
    if (refusesAuthority(err)) return next(notAuthorized());
    if (err instanceof ProjectNotFoundError || err instanceof AssetCategoryNotFoundError) return next(createNotFound());
    if (err instanceof NativeCategoryOutcomeError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, () => tellNativeOutcome(req, res, err), project, {
          status: err.status,
          message: nativeOutcomeText(err),
          notice: nativeOutcomeNotice(err),
          categoryId,
          native: err.outcome,
        });
      }
      return await redirectNativeOutcome(req, res, project, err);
    }
    if (err instanceof ProjectArchivedError) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_archived.text,
          notice: resolveProjectAssetCategoryNotice('category_archived'),
          categoryId,
        });
      }
      return renderCategoryAssetsPage(req, res, next, project, {
        status: 409,
        notice: resolveProjectAssetCategoryNotice('category_archived'),
      });
    }
    if (err instanceof ProjectAssetCategoryError && (err.code === 'HAS_ASSETS' || err.code === 'NOT_EMPTY')) {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_delete_disable_instead.text,
          notice: resolveProjectAssetCategoryNotice('category_delete_disable_instead'),
          categoryId,
        });
      }
      return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_delete_disable_instead'));
    }
    if (err instanceof ProjectAssetCategoryError && err.code === 'IN_USE') {
      if (enhanced) {
        return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
          status: 409,
          message: PROJECT_ASSET_CATEGORY_NOTICES.category_delete_in_use.text,
          notice: resolveProjectAssetCategoryNotice('category_delete_in_use'),
          categoryId,
        });
      }
      return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_delete_in_use'));
    }
    if (enhanced) {
      return await sendEnhancedCategoryManagementResponse(req, res, next, project, {
        status: 500,
        message: PROJECT_ASSET_CATEGORY_NOTICES.category_delete_failed.text,
        notice: resolveProjectAssetCategoryNotice('category_delete_failed'),
        categoryId,
      });
    }
    return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_delete_failed'));
  }
  return res.redirect(await buildCategoryAssetsRedirect(req, project.id, 'category_deleted'));
}));

/**
 * Parse the batch reorder form contract: one `orderedCategoryIds` field whose
 * value is a comma-separated list of canonical positive integer IDs. An empty
 * string represents the complete empty set; a missing field is invalid.
 */
function parseOrderedCategoryIds(raw) {
  if (raw === undefined || raw === null) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Submit the complete ordered category ID list.',
    });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be submitted as one comma-separated value.',
    });
  }
  if (raw === '') return [];
  if (!/^[1-9]\d*(?:,[1-9]\d*)*$/.test(raw)) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be canonical positive integers separated by commas.',
    });
  }

  const ids = raw.split(',').map((value) => Number(value));
  if (ids.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be safe positive integers.',
    });
  }
  return ids;
}

  return router;
}
