import express from 'express';
import {
  listProjectRecoveryDetails,
  ProcessingRecoveryEvidenceNotFoundError,
  ProcessingRecoveryEvidencePersistenceError,
} from '../services/processing-recovery-evidence-service.js';
import { ProjectOperationError } from '../services/project-operation-coordinator.js';
import { isProjectArchived } from '../services/project-state.js';

// Match the repository's opaque ID contract. The global JSON parser also caps body bytes.
const EVIDENCE_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const MAX_EVIDENCE_IDS = 1000;
// Native recovery identifiers as the worker parses them; the worker validates
// every value again against its records.
const OPERATION_ID = /^[0-9a-f]{32}$/;
const DIGEST = /^[0-9a-f]{32}$/;
const MAX_ORDINAL = 0xffffffff;
const MAX_TEXT = 4096;
const MAX_CURSOR = 512;

class RecoveryRequestError extends Error {
  constructor(message, field) {
    super(message);
    this.field = field;
  }
}

function sendError(res, status, code, message, field) {
  return res.status(status).json({ ok: false, error: { code, message, ...(field ? { field } : {}) } });
}

function projectId(value) {
  if (/^[1-9]\d*$/.exec(value)?.[0] !== value || !Number.isSafeInteger(Number(value))) {
    throw new RecoveryRequestError('projectId must be a positive integer.', 'projectId');
  }
  return Number(value);
}

function evidenceIds(body) {
  if (!body || typeof body !== 'object' || Array.isArray(body)
    || Object.keys(body).some((key) => key !== 'evidenceIds')) {
    throw new RecoveryRequestError('body must be a JSON object containing only evidenceIds.', 'body');
  }
  if (!Array.isArray(body.evidenceIds) || body.evidenceIds.length === 0 || body.evidenceIds.length > MAX_EVIDENCE_IDS) {
    throw new RecoveryRequestError(`evidenceIds must contain between 1 and ${MAX_EVIDENCE_IDS} IDs.`, 'evidenceIds');
  }
  if (body.evidenceIds.some((id) => typeof id !== 'string' || EVIDENCE_ID.exec(id)?.[0] !== id)) {
    throw new RecoveryRequestError('evidenceIds must contain valid evidence IDs.', 'evidenceIds');
  }
  return [...new Set(body.evidenceIds)];
}

function handleError(error, res) {
  if (error instanceof RecoveryRequestError) {
    return sendError(res, 400, 'INVALID_REQUEST', error.message, error.field);
  }
  if (error instanceof ProcessingRecoveryEvidenceNotFoundError) {
    return sendError(res, 404, error.code, 'Processing recovery evidence not found.');
  }
  if (error instanceof ProcessingRecoveryEvidencePersistenceError) {
    return sendError(res, 500, error.code, 'Recovery evidence metadata could not be saved. Retry cleanup to reconcile missing files.');
  }
  if (error instanceof ProjectOperationError && error.code === 'PROJECT_OPERATION_IN_PROGRESS') {
    return sendError(res, 409, error.code, 'An operation is already in progress for this project.');
  }
  return sendError(res, 500, 'INTERNAL_ERROR', 'Internal server error.');
}

// ─── Native recovery requests ────────────────────────────────────────────

/** A JSON object body, or a query, holding exactly the `required` keys and any of the `optional` ones. */
function body(value, required, optional = []) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new RecoveryRequestError('body must be a JSON object.', 'body');
  }
  const allowed = new Set([...required, ...optional]);
  const unexpected = Object.keys(value).find((key) => !allowed.has(key));
  if (unexpected !== undefined) throw new RecoveryRequestError(`${unexpected} is not accepted here.`, unexpected);
  const missing = required.find((key) => !Object.hasOwn(value, key));
  if (missing !== undefined) throw new RecoveryRequestError(`${missing} is required.`, missing);
  return value;
}

function matching(value, pattern, field) {
  if (typeof value !== 'string' || pattern.exec(value)?.[0] !== value) {
    throw new RecoveryRequestError(`${field} is not valid.`, field);
  }
  return value;
}

function text(value, field) {
  if (typeof value !== 'string' || value.length === 0 || value.length > MAX_TEXT) {
    throw new RecoveryRequestError(`${field} must be a non-empty string.`, field);
  }
  return value;
}

function ordinal(value) {
  if (!Number.isSafeInteger(value) || value < 0 || value > MAX_ORDINAL) {
    throw new RecoveryRequestError('ordinal must be a non-negative integer.', 'ordinal');
  }
  return value;
}

/**
 * The resumption position of a projection page, exactly as a previous page
 * named it. It only says where to resume; the records decide what follows.
 */
function cursor(raw) {
  if (raw === undefined) return null;
  let value;
  try {
    if (typeof raw !== 'string' || raw.length > MAX_CURSOR) throw new Error();
    value = JSON.parse(raw);
  } catch {
    throw new RecoveryRequestError('after is not a valid page position.', 'after');
  }
  const valid = value && typeof value === 'object' && !Array.isArray(value)
    && Object.keys(value).length === 4
    && (value.section === 'active' || value.section === 'history')
    && Number.isSafeInteger(value.key)
    && typeof value.operation_id === 'string' && OPERATION_ID.test(value.operation_id)
    && (value.item === null || (Number.isSafeInteger(value.item) && value.item >= 0 && value.item <= MAX_ORDINAL));
  if (!valid) throw new RecoveryRequestError('after is not a valid page position.', 'after');
  return value;
}

function reportsOf(raw) {
  if (raw === undefined) return null;
  if (typeof raw !== 'string' || /^[1-9]\d{0,15}$/.exec(raw)?.[0] !== raw || !Number.isSafeInteger(Number(raw))) {
    throw new RecoveryRequestError('reports must be a job number.', 'reports');
  }
  return Number(raw);
}

// Status, code and message for the failures of the native recovery client.
// The client is identified by its error names, not imported: nothing outside
// src/native depends on the native integration.
const NATIVE_FAILURES = Object.freeze({
  project_not_found: [404, 'PROJECT_NOT_FOUND', 'Project not found.'],
  project_directory_invalid: [409, 'RECOVERY_STORAGE_UNVERIFIED', 'The project has no recorded folder, so its storage was not checked or changed.'],
  project_not_owned: [409, 'RECOVERY_STORAGE_UNVERIFIED', 'The project folder could not be confirmed as this project\'s, so nothing was checked or changed.'],
  reconciliation_in_progress: [409, 'RECONCILIATION_IN_PROGRESS', 'A rescan of this project is already in progress.'],
  obligations_changed: [409, 'RECOVERY_CONFIRMATION_STALE', 'The affected items changed while they were read.'],
  generation_changed: [409, 'RECOVERY_DATABASE_CHANGED', 'The database changed since recovery started; nothing was settled.'],
  scan_failed: [502, 'RECOVERY_SCAN_FAILED', 'The rescan failed, so nothing was settled.'],
  interrupted: [503, 'RECOVERY_INTERRUPTED', 'Recovery stopped before it reported a result. What it did is unknown.'],
  protocol_error: [502, 'RECOVERY_FAILED', 'Recovery did not answer as expected.'],
});

// Recovery refused unadmitted work as temporarily busy: worth asking again
// shortly. Provisional (RS-01).
const NATIVE_BUSY_RETRY_AFTER_SECONDS = 1;

function handleNativeError(error, res) {
  // A delivery's own refusal (`native_busy`) or, for a read, the channel's.
  if (['NativeRecoveryError', 'NativeJobError'].includes(error?.name) && error.code === 'native_busy') {
    res.set('Retry-After', String(NATIVE_BUSY_RETRY_AFTER_SECONDS));
    return sendError(res, 503, 'RECOVERY_BUSY', 'Recovery is busy. Try again shortly.');
  }
  if (error?.name === 'NativeRecoveryError' && Object.hasOwn(NATIVE_FAILURES, error.code)) {
    const [status, code, message] = NATIVE_FAILURES[error.code];
    return sendError(res, status, code, message);
  }
  if (error?.name === 'WorkerErrorResponse') {
    // The worker refused the request itself, before anything was admitted.
    if (error.code === 'malformed_message') return sendError(res, 400, 'INVALID_REQUEST', 'The recovery request was not valid.');
    if (error.code === 'recovery_refused') {
      return sendError(res, 409, 'RECOVERY_DECISION_UNAVAILABLE', 'This decision is not available for the record as it is now.');
    }
    if (error.code === 'unknown_job' || error.code === 'no_recovery_result') {
      return sendError(res, 410, 'RECOVERY_RESULT_EXPIRED', 'That check is no longer available.');
    }
    return sendError(res, 502, 'RECOVERY_FAILED', 'Recovery refused the request.');
  }
  if (error instanceof RecoveryRequestError || error instanceof ProjectOperationError) return handleError(error, res);
  // The worker connection itself failed: no request reached recovery.
  return sendError(res, 503, 'RECOVERY_UNAVAILABLE', 'Recovery is unavailable.');
}

// A job as the worker settled it: its own state, result and failure.
const settledJob = (job) => (job ? {
  state: job.state, refused: job.refused, result: job.result, failure: job.failure,
} : null);

// What a scan reported, counted per coverage: the per-path list stays on the server.
function scanSummary(scan) {
  if (!scan) return null;
  const counts = {};
  for (const { coverage } of scan.coverage) counts[coverage] = (counts[coverage] || 0) + 1;
  return { project: scan.project, paths: scan.coverage.length, counts };
}

function reconciliation(outcome) {
  return {
    request: settledJob(outcome.request),
    scan: scanSummary(outcome.scan),
    settlement: settledJob(outcome.settlement),
  };
}

/**
 * Recovery Details over the native recovery client: the records-only
 * projection and obligations, and the explicit decisions. Each names its
 * project by the route; the client reads the project's directory and
 * archived state from the project record and native recovery decides every
 * eligibility, so a request here carries no authority beyond its identity.
 */
function mountNativeRecovery(router, base, { projectService, nativeRecovery }) {
  const known = (req, res) => {
    const id = projectId(req.params.id);
    if (!projectService.findById(id)) {
      sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
      return null;
    }
    return id;
  };

  router.get(base, async (req, res) => {
    try {
      const id = known(req, res);
      if (id === null) return undefined;
      const { after, reports } = body(req.query, [], ['after', 'reports']);
      const page = await nativeRecovery.view(id, { after: cursor(after), reportsOf: reportsOf(reports) });
      return res.json({
        ok: true,
        native: true,
        processingRestricted: page.processing_restricted === true,
        entries: page.entries,
        next: page.next,
      });
    } catch (error) {
      return handleNativeError(error, res);
    }
  });

  router.get(`${base}/obligations`, async (req, res) => {
    try {
      const id = known(req, res);
      if (id === null) return undefined;
      const query = body(req.query, ['operation', 'decision']);
      const operationId = matching(query.operation, OPERATION_ID, 'operation');
      const decision = query.decision === 'keep' || query.decision === 'accept' ? query.decision : null;
      if (!decision) throw new RecoveryRequestError('decision must be keep or accept.', 'decision');
      const { digest, obligations } = await nativeRecovery.obligations(id, operationId, decision);
      return res.json({ ok: true, digest, obligations });
    } catch (error) {
      return handleNativeError(error, res);
    }
  });

  const action = (name, run) => router.post(`${base}/${name}`, async (req, res) => {
    try {
      const id = known(req, res);
      if (id === null) return undefined;
      return res.json({ ok: true, ...(await run(id, req.body)) });
    } catch (error) {
      return handleNativeError(error, res);
    }
  });

  action('check', async (id, value) => {
    body(value, []);
    const job = await nativeRecovery.checkAgain(id);
    // Its number lets the next projection show what this pass established.
    return { job: { ...settledJob(job), id: job.jobId } };
  });
  action('acknowledge', async (id, value) => {
    const { operationId } = body(value, ['operationId']);
    return { job: settledJob(await nativeRecovery.acknowledge(id, matching(operationId, OPERATION_ID, 'operationId'))) };
  });
  action('keep', async (id, value) => {
    const { operationId, obligations } = body(value, ['operationId'], ['obligations']);
    return {
      job: settledJob(await nativeRecovery.keep(id, matching(operationId, OPERATION_ID, 'operationId'), {
        ...(obligations === undefined ? {} : { obligations: matching(obligations, DIGEST, 'obligations') }),
      })),
    };
  });
  action('dispose', async (id, value) => {
    const fields = body(value, ['operationId', 'ordinal'], ['path', 'stage', 'mode']);
    const target = fields.mode === undefined
      ? { path: text(fields.path, 'path'), stage: text(fields.stage, 'stage') }
      : { mode: matching(fields.mode, /^(file|empty_directory|tree)$/, 'mode') };
    if (fields.mode !== undefined && (fields.path !== undefined || fields.stage !== undefined)) {
      throw new RecoveryRequestError('A disposal names either a mode or a path and stage.', 'mode');
    }
    return {
      job: settledJob(await nativeRecovery.dispose(id, matching(fields.operationId, OPERATION_ID, 'operationId'), {
        ordinal: ordinal(fields.ordinal), ...target,
      })),
    };
  });
  action('reconcile', async (id, value) => {
    const { operationId, acceptCurrentFiles = false } = body(value, ['operationId'], ['acceptCurrentFiles']);
    if (typeof acceptCurrentFiles !== 'boolean') {
      throw new RecoveryRequestError('acceptCurrentFiles must be a boolean.', 'acceptCurrentFiles');
    }
    return reconciliation(await nativeRecovery.reconcile(id, matching(operationId, OPERATION_ID, 'operationId'), { acceptCurrentFiles }));
  });
  action('accept-current-situation', async (id, value) => {
    const { operationId, obligations } = body(value, ['operationId', 'obligations']);
    return reconciliation(await nativeRecovery.acceptCurrentSituation(id, matching(operationId, OPERATION_ID, 'operationId'), {
      obligations: matching(obligations, DIGEST, 'obligations'),
    }));
  });
}

/**
 * Mounted behind the application's shared authentication and CSRF middleware.
 * With `nativeRecovery` (only the isolated recovery acceptance composition
 * supplies it) Recovery Details presents native recovery instead, and the
 * legacy evidence routes are not mounted: every recovery record then has
 * exactly one owner.
 */
export function createProcessingRecoveryRouter({
  projectService, processingRecoveryEvidenceRepository, processingRecoveryGate,
  processingRecoveryEvidenceService = null, nativeRecovery = null,
}) {
  const router = express.Router();
  const base = '/:id/assets/processing/recovery';

  if (nativeRecovery) {
    mountNativeRecovery(router, base, { projectService, nativeRecovery });
    return router;
  }

  router.get(base, (req, res) => {
    try {
      const id = projectId(req.params.id);
      if (!projectService.findById(id)) return sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
      return res.json({
        ok: true,
        recoveryRequired: processingRecoveryGate.isRecoveryRequired(id),
        entries: listProjectRecoveryDetails(processingRecoveryEvidenceRepository, id),
      });
    } catch (error) {
      return handleError(error, res);
    }
  });

  for (const [action, method] of [['refresh', 'refreshEvidence'], ['cleanup', 'cleanupEvidence']]) {
    router.post(`${base}/${action}`, async (req, res) => {
      try {
        const id = projectId(req.params.id);
        const project = projectService.findById(id);
        if (!project) return sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
        if (isProjectArchived(project)) {
          return sendError(res, 409, 'PROJECT_ARCHIVED', 'This project is archived and read-only.');
        }
        const ids = evidenceIds(req.body);
        if (!processingRecoveryEvidenceService) {
          return sendError(res, 503, 'PROCESSING_RECOVERY_UNAVAILABLE', 'Recovery filesystem services are unavailable.');
        }
        // Refresh is advisory and unlocked. Cleanup owns shared coordinator acquisition and fresh proof.
        const results = await processingRecoveryEvidenceService[method](id, ids);
        return res.json({ ok: true, results });
      } catch (error) {
        return handleError(error, res);
      }
    });
  }
  return router;
}
