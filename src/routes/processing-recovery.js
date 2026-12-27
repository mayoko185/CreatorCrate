import express from 'express';
import { asyncRoute } from './async-route.js';

// Native recovery identifiers as the worker parses them; the worker validates
// every value again against its records.
const OPERATION_ID = /^[0-9a-f]{32}$/;
const DIGEST = /^[0-9a-f]{32}$/;
const DATABASE = /^[0-9a-f]{32}$/;
const MAX_ORDINAL = 0xffffffff;
const MAX_TEXT = 4096;
const MAX_CURSOR = 512;

class RecoveryRequestError extends Error {
  constructor(message, field) {
    super(message);
    this.field = field;
  }
}

// The request names a database that is no longer the one served.
class DatabaseReplacedError extends Error {}

function sendError(res, status, code, message, field) {
  return res.status(status).json({ ok: false, error: { code, message, ...(field ? { field } : {}) } });
}

function projectId(value) {
  if (/^[1-9]\d*$/.exec(value)?.[0] !== value || !Number.isSafeInteger(Number(value))) {
    throw new RecoveryRequestError('projectId must be a positive integer.', 'projectId');
  }
  return Number(value);
}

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

// Status, code and message for the failures of the native recovery client,
// identified by its error names.
const NATIVE_FAILURES = Object.freeze({
  project_not_found: [404, 'PROJECT_NOT_FOUND', 'Project not found.'],
  project_directory_invalid: [409, 'RECOVERY_STORAGE_UNVERIFIED', 'The project has no recorded folder, so its storage was not checked or changed.'],
  project_not_owned: [409, 'RECOVERY_STORAGE_UNVERIFIED', 'The project folder could not be confirmed as this project\'s, so nothing was checked or changed.'],
  project_busy: [409, 'PROJECT_OPERATION_IN_PROGRESS', 'Another operation of this project is in progress, so it was not rescanned and nothing was settled.'],
  reconciliation_in_progress: [409, 'RECONCILIATION_IN_PROGRESS', 'A rescan of this project is already in progress.'],
  obligations_changed: [409, 'RECOVERY_CONFIRMATION_STALE', 'The affected items changed while they were read.'],
  generation_changed: [409, 'RECOVERY_DATABASE_CHANGED', 'The database was replaced since these records were read, so nothing was changed.'],
  scan_failed: [502, 'RECOVERY_SCAN_FAILED', 'The rescan failed, so nothing was settled.'],
  interrupted: [503, 'RECOVERY_INTERRUPTED', 'Recovery stopped before it reported a result. What it did is unknown.'],
  protocol_error: [502, 'RECOVERY_FAILED', 'Recovery did not answer as expected.'],
});

// Recovery refused unadmitted work as temporarily busy: worth asking again
// shortly. Provisional (RS-01).
const NATIVE_BUSY_RETRY_AFTER_SECONDS = 1;

function handleError(error, res) {
  if (error instanceof RecoveryRequestError) {
    return sendError(res, 400, 'INVALID_REQUEST', error.message, error.field);
  }
  if (error instanceof DatabaseReplacedError) return sendError(res, ...NATIVE_FAILURES.generation_changed);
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
 *
 * A listing names the database it was read from (`database`), and whatever
 * continues it or decides on it must name the same one: a page left open
 * across a Restore can neither act on the restored records nor mix its
 * results with theirs.
 *
 * Mounted behind the application's shared authentication and CSRF middleware.
 */
export function createProcessingRecoveryRouter({
  projectService, processingRecoveryEvidenceRepository, processingRecoveryGate, nativeRecovery,
  isHandingOver = () => false,
}) {
  const router = express.Router();
  const base = '/:id/assets/processing/recovery';

  const served = (database) => {
    if (matching(database, DATABASE, 'database') !== nativeRecovery.database) throw new DatabaseReplacedError();
  };

  // The outgoing writers' records that recovery has not taken over, and the
  // gate they keep closed: reported so that an empty native listing is never
  // read as nothing outstanding. A gate counts as one record. While a
  // processing job runs, some of them may be its own; once it finished,
  // recovery may still be taking them over.
  const unadoptedLegacy = (id) => {
    const { groups, evidence } = processingRecoveryEvidenceRepository.countUnresolvedRecords(id);
    const gated = processingRecoveryGate.isRecoveryRequired(id);
    const records = groups + (gated ? 1 : 0);
    return records === 0 ? null : {
      records,
      files: evidence,
      restrictsProcessing: gated,
      processingActive: processingRecoveryGate.isHeld(id),
      handingOver: isHandingOver(id),
    };
  };

  const known = async (req, res) => {
    const id = projectId(req.params.id);
    if (!await projectService.find(id)) {
      sendError(res, 404, 'PROJECT_NOT_FOUND', 'Project not found.');
      return null;
    }
    return id;
  };

  router.get(base, asyncRoute(async (req, res) => {
    try {
      const id = await known(req, res);
      if (id === null) return undefined;
      const { database, after, reports } = body(req.query, [], ['database', 'after', 'reports']);
      if (database !== undefined || after !== undefined || reports !== undefined) served(database);
      // Counted before the page is read: records only ever move from there to
      // here, so one taken over meanwhile is reported twice, never not at all.
      const unadopted = unadoptedLegacy(id);
      const page = await nativeRecovery.view(id, { after: cursor(after), reportsOf: reportsOf(reports) });
      return res.json({
        ok: true,
        database: nativeRecovery.database,
        processingRestricted: page.processing_restricted === true,
        unadoptedLegacy: unadopted,
        entries: page.entries,
        next: page.next,
      });
    } catch (error) {
      return handleError(error, res);
    }
  }));

  router.get(`${base}/obligations`, asyncRoute(async (req, res) => {
    try {
      const id = await known(req, res);
      if (id === null) return undefined;
      const query = body(req.query, ['database', 'operation', 'decision']);
      served(query.database);
      const operationId = matching(query.operation, OPERATION_ID, 'operation');
      const decision = query.decision === 'keep' || query.decision === 'accept' ? query.decision : null;
      if (!decision) throw new RecoveryRequestError('decision must be keep or accept.', 'decision');
      const { digest, obligations } = await nativeRecovery.obligations(id, operationId, decision);
      return res.json({ ok: true, digest, obligations });
    } catch (error) {
      return handleError(error, res);
    }
  }));

  const action = (name, run) => router.post(`${base}/${name}`, asyncRoute(async (req, res) => {
    try {
      const id = await known(req, res);
      if (id === null) return undefined;
      const { database, ...fields } = body(req.body, ['database'], Object.keys(req.body ?? {}));
      served(database);
      return res.json({ ok: true, ...(await run(id, fields)) });
    } catch (error) {
      return handleError(error, res);
    }
  }));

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
  return router;
}
