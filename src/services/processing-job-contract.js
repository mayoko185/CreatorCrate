/**
 * What the application says of a processing job (GET /processing/jobs/:id),
 * whichever operation it is of: its states, the failures a page is told, and
 * the events its life leaves in the log. CreatorCrate Core alone runs jobs
 * (src/native/processing-client.js).
 */
export const PROCESSING_JOB_STATES = Object.freeze({
  QUEUED: 'queued',
  RUNNING: 'running',
  SUCCEEDED: 'succeeded',
  FAILED: 'failed',
  CANCELLED: 'cancelled',
});

export const PROCESSING_FAILURE = Object.freeze({
  code: 'PROCESSING_FAILED',
  message: 'Processing failed.',
});

// Filesystem state could not be positively restored or verified, so processing
// of the project stays closed until recovery settles it.
export const PROCESSING_RECOVERY_REQUIRED_FAILURE = Object.freeze({
  code: 'PROCESSING_RECOVERY_REQUIRED',
  message: 'Recovery required. CreatorCrate could not confirm the state of this project\'s files. Review Recovery Details, then run Preview again before applying.',
});

// Recovery still protects a file the job needs, so the job was refused. That
// nothing was changed is said only where the refusal itself establishes it
// (`error.nothingChanged`): the code alone does not tell how far the job came.
export const PROCESSING_PATH_PENDING_FAILURE = Object.freeze({
  code: 'NATIVE_PATH_PENDING',
  message: 'One or more affected files have pending recovery, so processing did not finish. Check Recovery Details for this project first, then try again.',
});
export const PROCESSING_PATH_PENDING_UNCHANGED_FAILURE = Object.freeze({
  code: PROCESSING_PATH_PENDING_FAILURE.code,
  message: 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.',
});

const PROCESSING_STALE_FAILURE = Object.freeze({
  code: 'PROCESSING_STALE',
  message: 'The project or a selected file changed before processing began, so nothing was changed. Run Preview again before applying.',
});
const PROCESSING_PUBLISHED_FAILURE = Object.freeze({
  code: 'PUBLISHED_RELEASE_PROTECTED',
  message: 'A selected file belongs to a published release and cannot be deleted, so nothing was changed.',
});
const PROCESSING_NOT_BEGUN_FAILURE = Object.freeze({
  code: PROCESSING_FAILURE.code,
  message: 'Processing could not begin, so nothing was changed. Run Preview again before applying.',
});

// Refusals made while a job was planned, by rules whose messages name no path
// of the host and are what a Preview would have told.
const PLANNING_REFUSALS = new Set(['AssetProcessingError', 'ProjectOwnershipError', 'WatermarkServiceError']);

export function clientFailureFor(error) {
  switch (error?.code) {
    case 'RECOVERY_REQUIRED': return PROCESSING_RECOVERY_REQUIRED_FAILURE;
    case 'NATIVE_PATH_PENDING':
      return error.nothingChanged === true ? PROCESSING_PATH_PENDING_UNCHANGED_FAILURE : PROCESSING_PATH_PENDING_FAILURE;
    default:
  }
  if (PLANNING_REFUSALS.has(error?.name) && typeof error.code === 'string' && typeof error.message === 'string') {
    return { code: error.code, message: `${error.message} Nothing was changed.` };
  }
  return PROCESSING_FAILURE;
}

/**
 * What is told of a job that Core ended before it recorded or staged anything,
 * by the reason Core gave: nothing of the project was changed.
 */
export function failureBeforeEffects(reason) {
  const text = typeof reason === 'string' ? reason : '';
  if (text.startsWith('unresolved recovery dependency: ')) return PROCESSING_PATH_PENDING_UNCHANGED_FAILURE;
  if (text.startsWith('Assets associated with a published release cannot be deleted')) return PROCESSING_PUBLISHED_FAILURE;
  if (text.startsWith('stale authorization: ') || text.startsWith('an asset is already recorded at ')) return PROCESSING_STALE_FAILURE;
  return PROCESSING_NOT_BEGUN_FAILURE;
}

const SAFE_RESULT_COUNT_FIELDS = Object.freeze([
  'requestedCount', 'changedCount', 'outputCount', 'publishedCount', 'replacedCount', 'unchangedCount', 'unfinishedCount',
]);

function safeResultSummary(result) {
  if (result === null || typeof result !== 'object') return null;
  const summary = {};
  for (const field of SAFE_RESULT_COUNT_FIELDS) {
    if (Number.isSafeInteger(result[field]) && result[field] >= 0) summary[field] = result[field];
  }
  return Object.keys(summary).length > 0 ? summary : null;
}

function errorForLog(error) {
  if (error && typeof error === 'object') return error;
  return {
    name: 'Error',
    message: typeof error === 'string' ? error : 'Unknown processing failure.',
  };
}

/**
 * Logs one processing job lifecycle event for `job` ({ id, projectId,
 * operation, assetCount }). Diagnostic only: a logging failure never affects
 * the job.
 */
export function logProcessingJobLifecycle(applicationLogger, level, event, job, { error, result } = {}) {
  if (!applicationLogger || typeof applicationLogger[level] !== 'function') return;
  try {
    const resultSummary = result === undefined ? null : safeResultSummary(result);
    applicationLogger[level]({
      kind: 'activity',
      subsystem: 'processing',
      event,
      message: `Processing job ${event.slice('processing.job.'.length).replaceAll('_', ' ')}.`,
      projectId: job.projectId,
      correlationId: job.id,
      context: {
        ...(job.operation ? { operation: job.operation } : {}),
        ...(job.assetCount !== null ? { assetCount: job.assetCount } : {}),
        ...(resultSummary ? { resultSummary } : {}),
      },
      ...(error ? { error: errorForLog(error) } : {}),
    });
  } catch {
    // Lifecycle logging is diagnostic only; processing state remains authoritative.
  }
}
