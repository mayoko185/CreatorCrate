import express from 'express';
import { CatalogueChangeError } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { refusesAuthority } from '../native/request-authority.js';
import { AssetProcessingError } from '../services/asset-processing-contracts.js';
import { AssetProcessingScopeError } from '../services/asset-processing-scope-service.js';
import { ProjectOwnershipError } from '../services/project-directory-ownership.js';
import { PROCESSING_RECOVERY_REQUIRED_FAILURE } from '../services/processing-job-contract.js';
import { WatermarkScanError } from '../native/watermark-scan-client.js';
import { WatermarkServiceError } from '../services/watermark-service.js';
import { WatermarkScaleMapServiceError } from '../services/watermark-scale-map-service.js';
import {
  PROCESSING_PRESET_OPERATION_TYPES,
  ProcessingPresetServiceError,
} from '../services/processing-preset-service.js';
import {
  PROCESSING_PRESET_CREATE_OPERATION,
  PROCESSING_PRESET_IMPORT_OPERATION,
  processingPresetCreationScope,
} from '../services/processing-preset-creation-operations.js';
import { separateCreationTransport } from '../middleware/creation-operation-transport.js';
import { asyncRoute } from './async-route.js';
import { runNativeCreationDelivery, sendCreationDisposition } from './creation-operations.js';
import {
  REPORT_WRAPPER, createResponseLedger, jointRelease, jsonBound, releaseWhenEnded, responseGone,
} from './processing-responses.js';

export {
  REPORT_PAGE_RESPONSE_BYTES, REPORT_READERS, RESPONSE_BYTES, RESPONSE_METADATA_BYTES, createResponseLedger,
  jsonBound, statusResponseBytes,
} from './processing-responses.js';

const DANGEROUS_KEYS = new Set(['__proto__', 'prototype', 'constructor']);
const FORBIDDEN_PATH_KEYS = new Set(['watermarkPath', 'scaleMapPath', 'projectRoot']);
// What plans each operation, and what makes the one job CreatorCrate Core
// carries it out in. Core plans Rename itself.
const OPERATION_METHODS = Object.freeze({
  archive: { plan: 'planArchives', job: 'archiveCreateJob' },
  [PROCESSING_PRESET_OPERATION_TYPES.WATERMARK]: { plan: 'planWatermark', job: 'watermarkCreateJob' },
  [PROCESSING_PRESET_OPERATION_TYPES.CONVERT]: { plan: 'planConvert', job: 'convertCreateJob' },
  [PROCESSING_PRESET_OPERATION_TYPES.WORKFLOW_PROMPT]: { plan: 'planWorkflowPromptEdit', job: 'workflowPromptEditJob' },
  rename: { plan: 'planRename', job: 'assetRenameJob', core: true },
});
const NON_APPLYABLE_ITEM_STATUSES = new Set(['unsupported', 'error', 'conflict', 'blocked']);

class ProcessingRouteError extends Error {
  constructor(message, { code = 'INVALID_REQUEST', field, status = 400 } = {}) {
    super(message);
    this.name = 'ProcessingRouteError';
    this.code = code;
    this.field = field;
    this.status = status;
  }
}

function isPlainObject(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function assertSafeJson(value, field = 'body') {
  if (Array.isArray(value)) {
    for (const item of value) assertSafeJson(item, field);
    return;
  }
  if (!isPlainObject(value)) {
    if (value !== null && typeof value === 'object') {
      throw new ProcessingRouteError(`${field} must contain only plain JSON objects and arrays.`, { field });
    }
    return;
  }
  for (const [key, item] of Object.entries(value)) {
    if (DANGEROUS_KEYS.has(key)) {
      throw new ProcessingRouteError(`${field} contains a forbidden key.`, { field });
    }
    assertSafeJson(item, field);
  }
}

function assertAllowedKeys(value, allowed, field = 'body') {
  if (!isPlainObject(value)) throw new ProcessingRouteError(`${field} must be a JSON object.`, { field });
  assertSafeJson(value, field);
  for (const key of Object.keys(value)) {
    if (!allowed.has(key)) {
      throw new ProcessingRouteError(`${field} contains an unsupported field: ${key}.`, { field: key });
    }
  }
}

function assertNoForbiddenPathKeys(value) {
  if (Array.isArray(value)) {
    for (const item of value) assertNoForbiddenPathKeys(item);
    return;
  }
  if (!isPlainObject(value)) return;
  for (const [key, item] of Object.entries(value)) {
    if (FORBIDDEN_PATH_KEYS.has(key)) {
      throw new ProcessingRouteError(`${key} is not accepted by processing routes.`, { field: key });
    }
    assertNoForbiddenPathKeys(item);
  }
}

function parsePositiveId(value, field = 'id') {
  if (typeof value !== 'string' && typeof value !== 'number') {
    throw new ProcessingRouteError(`${field} must be a positive integer.`, { code: 'INVALID_ID', field });
  }
  const text = String(value);
  if (!/^[1-9]\d*$/.test(text)) {
    throw new ProcessingRouteError(`${field} must be a positive integer.`, { code: 'INVALID_ID', field });
  }
  const id = Number(text);
  if (!Number.isSafeInteger(id)) {
    throw new ProcessingRouteError(`${field} must be a positive integer.`, { code: 'INVALID_ID', field });
  }
  return id;
}

function sendError(res, status, code, message, field) {
  return res.status(status).json({
    ok: false,
    error: { code: code || 'INVALID_REQUEST', message, ...(field ? { field } : {}) },
  });
}

function errorStatus(error) {
  if (error instanceof ProcessingRouteError) return error.status;
  if (Number.isInteger(error?.status) && error.status >= 400 && error.status < 600) return error.status;
  const code = error?.code || 'INVALID_REQUEST';
  if (code.endsWith('_NOT_FOUND') || code === 'PROJECT_NOT_FOUND' || code === 'ASSET_NOT_FOUND') return 404;
  if (/(?:_IN_USE|_TAMPERED|_ARCHIVED|_CONFLICT|_STALE|_BUSY|_PENDING|_RECOVERY_REQUIRED|PUBLISHED_RELEASE|DELETION_WITHHELD)/.test(code)) return 409;
  return 400;
}

function isExpectedError(error) {
  return error instanceof ProcessingRouteError
    || error instanceof AssetProcessingError
    || error instanceof AssetProcessingScopeError
    // Planning verifies project ownership; its codes and path-free messages
    // are safe to report (409 via the error's own status).
    || error instanceof ProjectOwnershipError
    || error instanceof WatermarkServiceError
    || error instanceof WatermarkScanError
    || error instanceof WatermarkScaleMapServiceError
    || error instanceof ProcessingPresetServiceError;
}

// The processing client's refusal to accept or report a job. Its codes
// and messages are internal; the client receives the processing contract's.
function isNativeProcessingError(error) {
  return error?.name === 'NativeProcessingError' || error?.name === 'NativeJobError';
}

// Native processing refused unadmitted work as temporarily busy: worth asking
// again shortly. Provisional (RS-01).
const NATIVE_BUSY_RETRY_AFTER_SECONDS = 1;

function sendNativeProcessingError(res, error) {
  if (error?.code === 'native_busy') {
    res.set('Retry-After', String(NATIVE_BUSY_RETRY_AFTER_SECONDS));
    return sendError(res, 503, 'PROCESSING_BUSY', 'Processing is busy. Try again shortly.');
  }
  return error?.code === 'native_unavailable'
    ? sendError(res, 503, 'PROCESSING_UNAVAILABLE', 'Processing is unavailable; restart the server to use it again.')
    : sendError(res, 503, 'PROCESSING_UNAVAILABLE', 'Processing could not accept the job. Try again.');
}

// Core could not be asked for the processing configuration or for what a plan
// reads of the catalogue, or could not tell what became of a change: its own
// message says what is known of it.
function sendConfigurationError(res, error) {
  const code = error.disposition === 'uncertain' ? 'PROCESSING_CONFIGURATION_UNCONFIRMED' : 'PROCESSING_CONFIGURATION_UNAVAILABLE';
  if (error.status === 503) res.set('Retry-After', String(NATIVE_BUSY_RETRY_AFTER_SECONDS));
  return sendError(res, error.status, code, error.message);
}

function handleError(error, res, next) {
  if (refusesAuthority(error)) {
    return sendError(res, 403, 'PROCESSING_NOT_AUTHORIZED', 'This page is no longer allowed to process the project. Reload it and try again.');
  }
  if (isNativeProcessingError(error)) return sendNativeProcessingError(res, error);
  if (error instanceof CatalogueReadError || error instanceof CatalogueChangeError) return sendConfigurationError(res, error);
  if (!isExpectedError(error)) return next(error);
  return sendError(res, errorStatus(error), error.code, error.message, error.field);
}

function sendReportError(error, res, next) {
  if (error?.code === 'report_unavailable') {
    return sendError(res, 404, 'PROCESSING_REPORT_NOT_FOUND', 'This processing job has no report.');
  }
  if (error?.code === 'report_expired') {
    return sendError(res, 410, 'PROCESSING_REPORT_EXPIRED', 'This processing job\'s report is no longer available.');
  }
  if (error?.code === 'report_cursor') {
    return sendError(res, 400, 'INVALID_REPORT_CURSOR', 'The report position is not one of that section.', 'position');
  }
  if (error?.code === 'native_busy') {
    return sendError(res, 503, 'PROCESSING_REPORT_BUSY', 'Too many report pages are being read. Try again.');
  }
  return handleError(error, res, next);
}

// The most bytes of `{"ok":true,"job":{…}}` besides its fields' values: the
// wrapper, field names and punctuation.
const STATUS_FRAME_BYTES = 160;

// Sends the status of `job` (summary first, EA-15),
// admitted to `responses` for an upper bound of its size computed from the
// job's fields before the projection, its text or its bytes exist; answered
// as temporarily busy when it cannot be charged, and not built for a client
// already gone.
function sendBoundedStatus(res, responses, job) {
  const report = job.report ?? undefined;
  const bound = STATUS_FRAME_BYTES + jsonBound(job.id) + jsonBound(job.state) + jsonBound(job.progress)
    + jsonBound(job.result) + jsonBound(job.error) + jsonBound(report) + jsonBound(job.planned ?? undefined);
  const permit = responses.admitStatus(bound);
  if (!permit) return sendError(res, 503, 'PROCESSING_STATUS_BUSY', 'Processing status is busy. Try again.');
  releaseWhenEnded(res, permit.release);
  if (responseGone(res)) return undefined;
  const body = Buffer.from(JSON.stringify({ ok: true, job: jobStatus(job) }));
  return res.status(200).type('application/json').send(body);
}

const REPORT_SECTIONS = new Set(['sources', 'artifacts', 'members', 'identities', 'diagnostics']);

function parseReportCount(value, field) {
  if (typeof value !== 'string' || !/^(?:0|[1-9][0-9]{0,15})$/.test(value) || !Number.isSafeInteger(Number(value))) {
    throw new AssetProcessingError(`${field} must be a non-negative integer.`, { code: 'INVALID_REPORT_CURSOR', field });
  }
  return Number(value);
}

// `section`, and the cursor `position` and `offset` given together or not at all.
function parseReportRequest(query) {
  const { section, position, offset } = query;
  if (typeof section !== 'string' || !REPORT_SECTIONS.has(section)) {
    throw new AssetProcessingError('section must be sources, artifacts, members, identities or diagnostics.', {
      code: 'INVALID_REPORT_SECTION', field: 'section',
    });
  }
  if (position === undefined && offset === undefined) return { section, cursor: null };
  return {
    section,
    cursor: { position: parseReportCount(position, 'position'), offset: parseReportCount(offset ?? '0', 'offset') },
  };
}

// What a job's status tells: bounded for every operation. A report-bearing job
// has its report's summary and no result; `planned` tells what it was to make,
// and a queued Rename, which bears none, its two counts.
function jobStatus(job) {
  return {
    id: job.id,
    state: job.state,
    progress: job.progress,
    result: job.result,
    error: job.error,
    ...(job.planned ? { planned: job.planned } : {}),
    ...(job.report ? { report: job.report } : {}),
  };
}

function parseJsonObject(value, field) {
  if (!isPlainObject(value)) throw new ProcessingRouteError(`${field} must be a JSON object.`, { field });
  assertSafeJson(value, field);
  return value;
}

async function normalizeScope(scope, { project, assetReads }) {
  const input = parseJsonObject(scope, 'scope');
  assertAllowedKeys(input, new Set(['type', 'assetIds', 'relativePath', 'recursive', 'entries', 'categoryId']), 'scope');

  if (input.type === 'project') return { type: 'directory', relativePath: '', recursive: true };
  if (input.type === 'category') {
    const categoryId = parsePositiveId(input.categoryId, 'scope.categoryId');
    // Its whole membership in the browser's default order: what a page of it
    // sorts by or shows never decides what is processed.
    const records = (await assetReads.category(project, categoryId)).rows
      .filter((asset) => asset.is_present === 1 || asset.is_present === true);
    if (records.length === 0) {
      throw new ProcessingRouteError('The category has no present assets to process.', {
        code: 'NO_ASSETS_SELECTED',
        field: 'scope.categoryId',
      });
    }
    return { type: 'selected', assetIds: records.map((asset) => asset.id) };
  }
  if (input.type === 'selected' || input.type === 'directory' || input.type === 'mixed') return input;
  throw new ProcessingRouteError('scope.type must be selected, directory, mixed, project, or category.', {
    code: 'INVALID_SCOPE',
    field: 'scope.type',
  });
}

function normalizeWatermarkIdentity(value, field) {
  const hasWatermarkId = Object.hasOwn(value, 'watermarkId');
  if (hasWatermarkId) value.watermarkId = parsePositiveId(value.watermarkId, field + '.watermarkId');
  return value;
}

function normalizeWatermarkRequestOptions(options) {
  return normalizeWatermarkIdentity({ ...options }, 'options');
}

function normalizeRenameRequestOptions(options) {
  assertAllowedKeys(options, new Set(['renames']), 'options');
  if (!Array.isArray(options.renames) || options.renames.length === 0) {
    throw new ProcessingRouteError('options.renames must be a non-empty array.', { field: 'options.renames' });
  }
  return {
    renames: options.renames.map((entry, index) => {
      const field = `options.renames[${index}]`;
      assertAllowedKeys(entry, new Set(['assetId', 'basename']), field);
      if (!Object.hasOwn(entry, 'assetId') || !Object.hasOwn(entry, 'basename')) {
        throw new ProcessingRouteError(`${field} must contain assetId and basename.`, { field });
      }
      if (typeof entry.basename !== 'string') {
        throw new ProcessingRouteError(`${field}.basename must be a string.`, { field: `${field}.basename` });
      }
      return {
        assetId: parsePositiveId(entry.assetId, `${field}.assetId`),
        basename: entry.basename,
      };
    }),
  };
}

function normalizeRuntimeResources(resources) {
  const normalized = normalizeWatermarkIdentity({ ...resources }, 'runtimeResources');
  for (const key of Object.keys(normalized)) {
    if (key === 'watermarkId') continue;
    if (normalized[key] !== null) normalized[key] = parsePositiveId(
      normalized[key],
      'runtimeResources.' + key,
    );
  }
  return normalized;
}

async function parseExecutionRequest(body, { operation, project, assetReads, processingPresetService }) {
  const input = parseJsonObject(body, 'body');
  assertAllowedKeys(input, new Set(['scope', 'options', 'presetId', 'runtimeResources']), 'body');
  if (operation === 'rename' && input.scope?.type !== 'selected') {
    throw new ProcessingRouteError('Rename requires an explicit selected asset scope.', {
      code: 'RENAME_REQUIRES_SELECTED_SCOPE',
      field: 'scope.type',
    });
  }
  const scope = await normalizeScope(input.scope, { project, assetReads });

  if (Object.hasOwn(input, 'presetId')) {
    if (Object.hasOwn(input, 'options')) {
      throw new ProcessingRouteError('A request must use either options or presetId, not both.', { field: 'options' });
    }
    const runtimeResources = input.runtimeResources ?? {};
    assertAllowedKeys(runtimeResources, new Set(['watermarkId']), 'runtimeResources');
    const normalizedRuntimeResources = normalizeRuntimeResources(runtimeResources);
    const preset = await processingPresetService.resolvePresetForExecution(
      parsePositiveId(input.presetId, 'presetId'),
      normalizedRuntimeResources,
    );
    if (preset.operationType !== operation) {
      throw new ProcessingRouteError('The selected preset belongs to a different processing operation.', {
        code: 'PRESET_OPERATION_MISMATCH',
        field: 'presetId',
      });
    }

    const options = { ...preset.options };
    if (operation === 'watermark') {
      if (Object.hasOwn(normalizedRuntimeResources, 'watermarkId')) {
        options.watermarkId = normalizedRuntimeResources.watermarkId;
      } else if (preset.watermarkId !== null && preset.watermarkId !== undefined) {
        options.watermarkId = preset.watermarkId;
      }
    }
    return { scope, options, preset };
  }

  if (Object.hasOwn(input, 'runtimeResources')) {
    throw new ProcessingRouteError('runtimeResources requires presetId.', { field: 'runtimeResources' });
  }
  let options = parseJsonObject(input.options, 'options');
  assertNoForbiddenPathKeys(options);
  if (operation === 'watermark' && Object.hasOwn(options, 'scaleMapId')) {
    throw new ProcessingRouteError('options contains an unsupported field: scaleMapId.', { field: 'scaleMapId' });
  }
  if (operation === 'watermark') options = normalizeWatermarkRequestOptions(options);
  if (operation === 'rename') options = normalizeRenameRequestOptions(options);
  return { scope, options, preset: null };
}

function assertResourceRequest(body, allowed) {
  const input = parseJsonObject(body, 'body');
  assertAllowedKeys(input, new Set(allowed), 'body');
  return input;
}

function planApplyError(entry, fallbackCode = 'PLAN_NOT_APPLYABLE', fallbackMessage = 'The processing plan cannot be applied.') {
  return new AssetProcessingError(entry?.reason || fallbackMessage, { code: entry?.reasonCode || entry?.code || fallbackCode });
}

function assertApplyablePlan(plan, operation) {
  const item = Array.isArray(plan?.items)
    ? plan.items.find((candidate) => NON_APPLYABLE_ITEM_STATUSES.has(candidate?.status)
      || (candidate?.status === 'skipped' && candidate?.operationEligibility === 'unsupported'))
    : null;
  if (item) throw planApplyError(item);

  const blocker = Array.isArray(plan?.operationBlockers) ? plan.operationBlockers[0] : null;
  if (blocker) throw planApplyError(blocker);

  const archives = Array.isArray(plan?.archives) ? plan.archives : [];
  const archiveOutputRequested = operation === 'archive' || plan?.options?.makeArchives || plan?.options?.makeCbz;
  const assetIds = Array.isArray(plan?.assetIds) ? plan.assetIds : [];
  if (operation !== 'archive' && assetIds.length === 0) {
    throw new AssetProcessingError('No assets selected.', { code: 'NO_ASSETS_SELECTED' });
  }

  if (archiveOutputRequested || archives.length > 0) {
    if (archiveOutputRequested && archives.length === 0) {
      throw planApplyError(null, 'NO_ARCHIVE_OUTPUT', 'The processing plan does not contain an archive to create.');
    }
    const archive = archives.find((candidate) => candidate?.status !== 'ready');
    if (archive) throw planApplyError(archive);
  }
  return assetIds;
}

function sendRecoveryRequired(res) {
  const { code, message } = PROCESSING_RECOVERY_REQUIRED_FAILURE;
  return sendError(res, 409, code, message);
}

// Answers a request for a project that recovery keeps closed to processing,
// which Core alone can tell. While it cannot, nothing is processed. True once
// answered.
async function refusedByRecovery(res, projectId, recoveryRestriction) {
  if (!recoveryRestriction) return false;
  try {
    if (!await recoveryRestriction(projectId)) return false;
  } catch (error) {
    if (refusesAuthority(error)) throw error;
    res.set('Retry-After', String(NATIVE_BUSY_RETRY_AFTER_SECONDS));
    sendError(res, 503, 'PROCESSING_RECOVERY_UNCONFIRMED', 'CreatorCrate could not confirm whether recovery restricts this project, so nothing was processed. Try again shortly.');
    return true;
  }
  sendRecoveryRequired(res);
  return true;
}

function createExecutionHandler({
  operation, mode, projectService, assetReads, planner, jobOf, processingPresetService, processingClient, recoveryRestriction,
}) {
  const methods = OPERATION_METHODS[operation];
  return async (req, res, next) => {
    let reservation = null;
    try {
      const projectId = parsePositiveId(req.params.id, 'projectId');
      const project = await projectService.find(projectId);
      if (!project) return sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
      if (project.archived_at || project.status === 'archived') {
        return sendError(res, 409, 'PROJECT_ARCHIVED', 'Archived projects cannot be processed.');
      }
      // Until recovery settles the project, neither a Preview nor an Apply may
      // describe or act on its uncertain files.
      if (await refusedByRecovery(res, projectId, recoveryRestriction)) return undefined;

      const { scope, options } = await parseExecutionRequest(req.body, {
        operation, project, assetReads, processingPresetService,
      });
      reservation = mode === 'apply' ? processingClient.reserveSubmission(projectId) : null;
      const plan = await planner[methods.plan](projectId, scope, options);
      if (mode === 'plan') return res.json({ ok: true, operation, plan });

      const assetIds = assertApplyablePlan(plan, operation);
      // The planner owns each operation's normalization/validation contract.
      // Reuse its normalized options and resolved asset IDs so the queued
      // execution receives the exact data that was synchronously accepted.
      const { present, ...job } = jobOf(projectId, assetIds, plan.options);
      const jobId = await processingClient.submit({
        ...job,
        projectId,
        operation,
        assetCount: assetIds.length,
        reservation,
        ...(present ? {
          present: (retained) => {
            const result = present(retained);
            return result === null ? null : { result, refreshUrl: `/projects/${projectId}/assets` };
          },
        } : {}),
      });
      reservation = null;
      return res.status(202).json({ ok: true, operation, jobId });
    } catch (error) {
      return handleError(error, res, next);
    } finally {
      reservation?.release();
    }
  };
}

/**
 * Global managed resources mount at /processing and project execution routes
 * mount at /projects. Category scope is deliberately concrete-category only:
 * it resolves the current project's present assets in canonical browser order.
 */
export function createProcessingRouter({
  projectService,
  // The asset reads of CreatorCrate Core (native/catalogue-client.js).
  assetReads,
  assetProcessingScopeService,
  assetProcessingPlanner,
  assetProcessingService,
  // The plans of a Rename (asset-rename-planner.js), and the job Core renames
  // the files in (`renameJob` of asset-action-client.js).
  assetRenamePlanner = null,
  assetRenameJob = null,
  watermarkService,
  watermarkDefaultService,
  watermarkScaleMapService,
  processingPresetService,
  // The one processing client (native/processing-client.js), and whether
  // recovery keeps a project closed to processing.
  processingClient = null,
  recoveryRestriction = null,
  applicationLogger = null,
  creationOperationOrchestrator = null,
  // Core's catalogue changes, which complete a keyed preset creation.
  catalogueChanges = null,
  // The combined status and detail response allowance; injected only to
  // observe it in tests.
  responseLedger = createResponseLedger(),
} = {}) {
  if (!watermarkService || typeof watermarkService.listWatermarks !== 'function') throw new TypeError('watermarkService is required');
  if (!watermarkDefaultService || typeof watermarkDefaultService.getDefaultWatermarkId !== 'function'
    || typeof watermarkDefaultService.setDefaultWatermarkId !== 'function') throw new TypeError('watermarkDefaultService is required');
  if (!watermarkScaleMapService || typeof watermarkScaleMapService.getScaleMap !== 'function'
    || typeof watermarkScaleMapService.replaceScaleMap !== 'function') throw new TypeError('watermarkScaleMapService is required');
  if (!processingPresetService || typeof processingPresetService.listPresets !== 'function') throw new TypeError('processingPresetService is required');

  const router = express.Router();
  const logAction = (level, event, context = {}, kind = 'activity') => {
    try {
      applicationLogger?.[level]?.({
        subsystem: 'processing',
        event,
        level,
        kind,
        message: `Processing ${event.slice('processing.'.length).replaceAll('.', ' ')}.`,
        context,
      });
    } catch {
      // Logging is observational and cannot change processing command results.
    }
  };
  const hasExecutionSurface = projectService
    && assetReads
    && assetProcessingScopeService
    && assetProcessingPlanner
    && assetProcessingService
    && typeof projectService.find === 'function'
    && typeof assetReads.category === 'function'
    && typeof assetProcessingScopeService.resolveAssetProcessingScope === 'function';

  if (hasExecutionSurface) {
    if (['submit', 'getJob', 'getJobReport', 'cancel', 'reserveSubmission'].some((method) => typeof processingClient?.[method] !== 'function')) {
      throw new TypeError('processingClient is required for processing execution routes');
    }
    for (const [operation, methods] of Object.entries(OPERATION_METHODS)) {
      const planner = methods.core ? assetRenamePlanner : assetProcessingPlanner;
      const jobOf = (methods.core ? { assetRenameJob } : assetProcessingService)[methods.job];
      if (typeof planner?.[methods.plan] !== 'function') continue;
      // What is planned has no other executor: a composition that offers it
      // without its job is wrong, not without the operation.
      if (typeof jobOf !== 'function') throw new TypeError(`${methods.job} is required to offer ${operation}`);
      const handler = {
        operation, projectService, assetReads, planner, jobOf, processingPresetService, processingClient, recoveryRestriction,
      };
      router.post(`/projects/:id/assets/processing/${operation}/plan`, asyncRoute(createExecutionHandler({ ...handler, mode: 'plan' })));
      router.post(`/projects/:id/assets/processing/${operation}/apply`, asyncRoute(createExecutionHandler({ ...handler, mode: 'apply' })));
    }

    if (typeof assetProcessingPlanner.renderWatermarkPreview === 'function') {
      router.post('/projects/:id/assets/processing/watermark/preview-image', asyncRoute(async (req, res, next) => {
        try {
          const projectId = parsePositiveId(req.params.id, 'projectId');
          const project = await projectService.find(projectId);
          if (!project) return sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
          if (project.archived_at || project.status === 'archived') {
            return sendError(res, 409, 'PROJECT_ARCHIVED', 'Archived projects cannot be processed.');
          }
          // The preview reads and renders a project file; an unresolved
          // project's files are not rendered until recovery settles them.
          if (await refusedByRecovery(res, projectId, recoveryRestriction)) return undefined;
          const { scope, options } = await parseExecutionRequest(req.body, {
            operation: 'watermark', project, assetReads, processingPresetService,
          });
          const preview = await assetProcessingPlanner.renderWatermarkPreview(projectId, scope, options);
          if (!preview) return res.status(204).end();
          return res
            .type(preview.contentType)
            .set('Cache-Control', 'no-store')
            .set('X-CreatorCrate-Preview-Source', encodeURIComponent(preview.filename))
            .set('X-CreatorCrate-Preview-Eligible-Count', String(preview.eligibleCount))
            .set('X-CreatorCrate-Preview-Variant', preview.variant)
            .send(preview.buffer);
        } catch (error) {
          return handleError(error, res, next);
        }
      }));
    }
  }

  // Every job is read from the one authority that accepted it.
  if (processingClient) {
    const responses = responseLedger;
    router.get('/processing/jobs/:id', asyncRoute(async (req, res, next) => {
      try {
        const job = await processingClient.getJob(req.params.id);
        if (!job) return sendError(res, 404, 'PROCESSING_JOB_NOT_FOUND', 'Processing job not found.');
        return sendBoundedStatus(res, responses, job);
      } catch (error) {
        return handleError(error, res, next);
      }
    }));

    if (typeof processingClient.getJobReport === 'function') {
      router.get('/processing/jobs/:id/report', asyncRoute(async (req, res, next) => {
        let request;
        try {
          request = parseReportRequest(req.query);
        } catch (error) {
          return handleError(error, res, next);
        }
        // Admitted only within the shared allowance, before anything is
        // read; refused at once otherwise, holding nothing (CAP-01). The
        // reader and its bytes stay charged until both the native retrieval
        // (and the page it produced) and the response have ended: a client
        // that goes away first does not free them while the retrieval still
        // owns its exchange or its page.
        const permit = responses.admitDetail();
        if (!permit) return sendError(res, 503, 'PROCESSING_REPORT_BUSY', 'Too many report pages are being read. Try again.');
        const end = jointRelease(permit, ['retrieval', 'response']);
        releaseWhenEnded(res, () => end('response'));
        let page;
        try {
          page = await processingClient.getJobReport(req.params.id, request);
        } catch (error) {
          end('retrieval');
          if (responseGone(res)) return undefined;
          return sendReportError(error, res, next);
        }
        try {
          if (responseGone(res)) return undefined;
          if (!page) return sendError(res, 404, 'PROCESSING_JOB_NOT_FOUND', 'Processing job not found.');
          // The report object as copied once from the worker's frame,
          // written as it is inside the response's wrapper, never parsed
          // into a tree or serialized again here; from here the response
          // owns the page until it ends.
          res.status(200)
            .set('Cache-Control', 'no-store')
            .type('application/json')
            .set('Content-Length', String(REPORT_WRAPPER.length + page.body.length + 1));
          res.write(REPORT_WRAPPER);
          res.write(page.body);
          return res.end('}');
        } catch (error) {
          if (responseGone(res)) return undefined;
          return handleError(error, res, next);
        } finally {
          end('retrieval');
        }
      }));
    }

    router.post('/processing/jobs/:id/cancel', asyncRoute(async (req, res, next) => {
      try {
        const job = await processingClient.getJob(req.params.id);
        if (!job) return sendError(res, 404, 'PROCESSING_JOB_NOT_FOUND', 'Processing job not found.');
        if (!await processingClient.cancel(req.params.id)) {
          return sendError(res, 409, 'PROCESSING_JOB_NOT_CANCELLABLE', 'Only queued processing jobs can be cancelled.');
        }
        // A job stopped before it started is reported queued until Core reports
        // it settled, here and on every later read.
        const current = await processingClient.getJob(req.params.id);
        if (!current) return sendError(res, 404, 'PROCESSING_JOB_NOT_FOUND', 'Processing job not found.');
        return sendBoundedStatus(res, responses, current);
      } catch (error) {
        return handleError(error, res, next);
      }
    }));
  }

  router.get('/processing/watermarks', asyncRoute(async (_req, res, next) => {
    try { return res.json({ ok: true, watermarks: await watermarkService.listWatermarks() }); } catch (error) { return handleError(error, res, next); }
  }));
  router.post('/processing/watermarks/scan', asyncRoute(async (_req, res, next) => {
    try {
      const scan = await watermarkService.scanWatermarks();
      const scanContext = Object.fromEntries(['added', 'updated', 'restored', 'removed', 'failed', 'total']
        .filter((key) => Number.isSafeInteger(scan?.[key]))
        .map((key) => [key, scan[key]]));
      logAction(Number.isSafeInteger(scan?.failed) && scan.failed > 0 ? 'warn' : 'info', 'processing.watermark.scan.completed', scanContext, 'diagnostic');
      return res.json({ ok: true, scan });
    } catch (error) { return handleError(error, res, next); }
  }));
  router.get('/processing/watermarks/default', asyncRoute(async (_req, res, next) => {
    try { return res.json({ ok: true, watermarkId: await watermarkDefaultService.getDefaultWatermarkId() }); } catch (error) { return handleError(error, res, next); }
  }));
  router.post('/processing/watermarks/default', asyncRoute(async (req, res, next) => {
    let outcome;
    try {
      const body = assertResourceRequest(req.body, ['watermarkId']);
      outcome = await watermarkDefaultService.setDefaultWatermarkId(parsePositiveId(body.watermarkId, 'watermarkId'));
    } catch (error) { return handleError(error, res, next); }
    const { watermarkId, changed } = outcome;
    if (changed) logAction('info', 'processing.watermark.default.changed', { watermarkId });
    return res.json({ ok: true, watermarkId });
  }));
  router.get('/processing/watermarks/:id/image', asyncRoute(async (req, res, next) => {
    try {
      const { bytes } = await watermarkService.readCurrent(parsePositiveId(req.params.id, 'watermarkId'));
      // The file may be replaced between operations under the same URL, so the
      // browser revalidates against the content ETag instead of reusing an
      // earlier image.
      return res.type('png').set('Cache-Control', 'private, no-cache').send(bytes);
    } catch (error) { return handleError(error, res, next); }
  }));

  router.get('/processing/scale-map', asyncRoute(async (_req, res, next) => {
    try { return res.json({ ok: true, definition: (await watermarkScaleMapService.getScaleMap()).definition }); } catch (error) { return handleError(error, res, next); }
  }));
  router.post('/processing/scale-map/replace', asyncRoute(async (req, res, next) => {
    let outcome;
    try {
      const body = assertResourceRequest(req.body, ['definition']);
      outcome = await watermarkScaleMapService.replaceScaleMap(body.definition);
    } catch (error) { return handleError(error, res, next); }
    const { scaleMap, entryCount, changed } = outcome;
    if (changed) logAction('info', 'processing.scale_map.updated', { entryCount });
    return res.json({ ok: true, definition: scaleMap.definition });
  }));

  router.get('/processing/presets', asyncRoute(async (req, res, next) => {
    try {
      const operationType = req.query.operationType;
      if (operationType !== undefined && Array.isArray(operationType)) {
        throw new ProcessingRouteError('operationType must be a string.', { field: 'operationType' });
      }
      return res.json({ ok: true, presets: await processingPresetService.listPresets({ operationType }) });
    } catch (error) { return handleError(error, res, next); }
  }));
  // ID-07.2e — keyed Save as preset (processing.preset.create,
  // processing-preset-creation-operations.js). JSON only: the scripted name
  // form of the Convert, Workflow Prompt and Watermark dialogs is the one
  // keyed caller. CreatorCrate Core commits the preset, its identity row and
  // the receipt together; a same-ticket retry replays the original preset instead of
  // reporting its name as taken. A committed delivery (first or replayed)
  // carries `preset` (the existing answer's field) while the preset still
  // exists; a refusal with field messages carries `errors`. Every other
  // outcome is the shared typed contract only (the client keeps the draft on
  // its recovery panel). The activity is recorded once, after the delivery
  // that itself committed. The type requires a key, so an unkeyed request is
  // answered 428 CREATION_KEY_REQUIRED before any domain work. A top-level
  // `watermarkId` is accepted and ignored, as it always was.
  const deliverNatively = (delivered, request) => catalogueChanges.create(delivered, request);
  router.post('/processing/presets', asyncRoute(async (req, res) => {
    if (!creationOperationOrchestrator || !catalogueChanges) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
    const input = separateCreationTransport(req.body || {});
    const operationType = typeof input?.operationType === 'string' ? input.operationType : '';
    return runNativeCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: PROCESSING_PRESET_CREATE_OPERATION,
      scope: processingPresetCreationScope(operationType),
      input,
      deliverNatively,
      presentation: (disposition) => {
        if (disposition.disposition === 'committed') {
          return disposition.result?.state === 'available' ? { preset: disposition.result.result } : null;
        }
        if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
          return { errors: { ...disposition.fields } };
        }
        return null;
      },
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        const preset = disposition.result.result;
        logAction('info', 'processing.preset.created', { presetId: preset.id, operationType: preset.operationType });
      },
    });
  }));
  // ID-07.3 — keyed Import presets (processing.preset.import,
  // processing-preset-creation-operations.js). JSON only: the scripted Import
  // presets action of the Convert, Workflow Prompt and Watermark dialogs is
  // the one keyed caller. CreatorCrate Core commits the imported presets,
  // their batch and the receipt together; a same-ticket retry replays the original import instead
  // of importing the bundle again. A committed delivery (first or replayed)
  // carries the existing answer's fields (`imported`, `renamed`, `presets`)
  // while the batch is readable; a refusal with field messages carries
  // `errors`. Every other outcome is the shared typed contract only. The
  // activity is recorded once, after the delivery that itself committed.
  // The type requires a key, so an unkeyed request is answered 428
  // CREATION_KEY_REQUIRED before any domain work.
  router.post('/processing/presets/import', asyncRoute(async (req, res) => {
    if (!creationOperationOrchestrator || !catalogueChanges) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
    const input = separateCreationTransport(req.body || {});
    const operationType = typeof input?.operationType === 'string' ? input.operationType : '';
    return runNativeCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: PROCESSING_PRESET_IMPORT_OPERATION,
      scope: processingPresetCreationScope(operationType),
      input,
      deliverNatively,
      presentation: (disposition) => {
        if (disposition.disposition === 'committed') {
          if (disposition.result?.state !== 'available') return null;
          const { imported, renamed, presets } = disposition.result.result;
          return { imported, renamed, presets };
        }
        if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
          return { errors: { ...disposition.fields } };
        }
        return null;
      },
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        const { imported, renamed, operationType: type } = disposition.result.result;
        if (imported > 0) logAction('info', 'processing.preset.imported', { imported, renamed, operationType: type });
      },
    });
  }));
  router.post('/processing/presets/:id/rename', asyncRoute(async (req, res, next) => {
    let outcome;
    try {
      const body = assertResourceRequest(req.body, ['displayName']);
      outcome = await processingPresetService.renamePreset(parsePositiveId(req.params.id, 'presetId'), body.displayName);
    } catch (error) { return handleError(error, res, next); }
    const { preset, changed } = outcome;
    if (changed) logAction('info', 'processing.preset.renamed', { presetId: preset.id, operationType: preset.operationType });
    return res.json({ ok: true, preset });
  }));
  router.post('/processing/presets/:id/replace', asyncRoute(async (req, res, next) => {
    let outcome;
    try {
      const body = assertResourceRequest(req.body, ['config', 'watermarkId']);
      assertNoForbiddenPathKeys(body.config);
      outcome = await processingPresetService.replacePreset(parsePositiveId(req.params.id, 'presetId'), body);
    } catch (error) { return handleError(error, res, next); }
    const { preset, changed } = outcome;
    if (changed) logAction('info', 'processing.preset.updated', { presetId: preset.id, operationType: preset.operationType });
    return res.json({ ok: true, preset });
  }));
  router.post('/processing/presets/:id/delete', asyncRoute(async (req, res, next) => {
    let id;
    try {
      id = parsePositiveId(req.params.id, 'presetId');
      await processingPresetService.deletePreset(id);
    } catch (error) { return handleError(error, res, next); }
    logAction('info', 'processing.preset.deleted', { presetId: id });
    return res.json({ ok: true, id });
  }));

  return router;
}
