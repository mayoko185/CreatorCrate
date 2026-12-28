/**
 * Thin client of the project scans CreatorCrate Core carries out
 * (native/creatorcrate-native/src/scan/mod.rs). Core alone proves the
 * project's directory, traverses it, decides what is protected and makes the
 * catalogue what it found, in one transaction that also logs the scan. This
 * client reads no file and no database: it asks for the scan, follows its job
 * and returns what Core says it established.
 *
 * Each scan is one `project_scan` job, submitted and authorized under the
 * calling web request's own authority and CSRF evidence
 * (src/native/job-delivery.js). Core runs the scans of a project one after
 * another, beside every other work of it, so none is refused or held up for
 * another: no Node.js project coordination is taken here. The job's record is
 * released however the scan ended; a session whose release cannot be
 * confirmed is retired, which ends it as well.
 *
 * With `requestJob`, the job that retained a reconciliation request, the scan
 * carries that request out and tells what it established of it: the coverage
 * the settlement of the request takes, unchanged (src/native/recovery.js).
 *
 * Between a scan and the file actions this process still carries out stands
 * the fence (src/native/stage4-scan-fence.js): the scan is asked for only once
 * none of the project is under way, and repeated once, never more, if one took
 * place while it ran. Whoever settles from a scan does so with what this
 * returns, so a settled scan is never repeated.
 *
 * Only the wait before Core is asked ends with the request (`signal`): a lost
 * browser cancels nothing that was accepted.
 *
 * The application's own scans (createScheduledScanClient) are asked for in a
 * class of requests of their own (native/creatorcrate-native/src/scan/scheduled.rs):
 * they carry no authority, take none from a request they happen to run
 * beside, and offer nothing a request must be authorized for.
 */
import { NativeJobError, absent, nativeJobChannel } from './job-delivery.js';
import { ScanInterruptedError } from './stage4-scan-fence.js';
import {
  GENERATION_CHANGED, PROJECT_SCAN, SCAN_PROCEED, SCAN_READ, SCAN_SUBMIT, SCHEDULED_SCAN, WorkerErrorResponse, readProjectScan, readScanSchedule,
} from './worker-protocol.js';

/** A scan Core ended without reconciling anything, by its stable `code`. */
export class ProjectScanError extends Error {
  constructor(code, { detail = null, jobId } = {}) {
    super(`The project scan did not complete (${code}${detail === null ? '' : `: ${detail}`}).`);
    this.name = 'ProjectScanError';
    this.code = code;
    this.detail = detail;
    this.jobId = jobId;
  }
}

// How a scan ends that an action moving the project's files or directory
// interrupted: worth repeating once such an action took place.
const DISTURBED = new Set([
  'IDENTITY_CHANGED', 'PROJECT_DIRECTORY_MISSING', 'PROJECT_DIRECTORY_INVALID', 'PROJECT_DIRECTORY_UNREADABLE',
  'MARKER_MISSING', 'MARKER_UNREADABLE', 'SCAN_UNREADABLE',
]);

const LOG_KINDS = new Set(['activity', 'diagnostic']);

function assertProjectId(projectId) {
  if (!Number.isSafeInteger(projectId) || projectId <= 0) throw new TypeError('A project ID must be a positive integer.');
}

const delivering = () => ({ cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true });

// One scan as `run` carries it out, begun once no file action of the project
// is under way and repeated once if one took place meanwhile. `run` resolves
// with what the job reported, or null where none was made; so does this. Only
// `repeating` ends the wait before the repetition.
async function fenced(fence, projectId, { signal, repeating }, run) {
  const epoch = await fence.settled(projectId, { signal });
  const first = await run();
  if (first === null) return null;
  let last = first;
  if (!fence.unchanged(projectId, epoch) && (first.code === null || DISTURBED.has(first.code))) {
    await fence.settled(projectId, { signal: repeating });
    last = await run();
    // Another scan of the project began since, and sees what this one missed.
    if (last === null) {
      if (first.code !== null) return null;
      last = first;
    }
  }
  if (last.code !== null) throw new ProjectScanError(last.code, last);
  const changes = (name) => last[name] + (last === first || first.code !== null ? 0 : first[name]);
  return Object.freeze({
    added: changes('added'),
    updated: changes('updated'),
    removed: changes('removed'),
    total: last.total,
    held: last.held,
    unconfirmed: last.unconfirmed,
    reconciliation: last.reconciliation,
  });
}

/**
 * @param {object} deps
 * @param {object} deps.connection - the hosted worker connection, or a
 *   qualification session granted the recovery capability
 * @param {ReturnType<import('./stage4-scan-fence.js').createStage4ScanFence>} deps.fence
 * @param {number} [deps.pollMs] - interval between job status requests
 */
export function createScanClient({ connection, fence, pollMs = 20 }) {
  if (!connection) throw new Error('createScanClient requires a worker connection.');
  if (!fence) throw new Error('createScanClient requires the fence of the file actions of this process.');
  const channel = nativeJobChannel(connection);

  // Follows the admitted job and ends its record; what it reported, decoded.
  async function follow(projectId, jobId, consume) {
    if (connection.gated === true) {
      const delivery = delivering();
      const outcome = await channel.follow(delivery, {
        projectId,
        jobId,
        projectOperationCoordinator: null,
        registration: null,
        pollMs,
        consume,
        prepare: () => {
          fence.assertOpen();
          return { text: '', paths: 0 };
        },
      });
      if (delivery.refusal !== undefined) throw delivery.refusal;
      return outcome;
    }
    let recorded = true;
    try {
      return await channel.followUngated(jobId, { registration: null, pollMs, projectId, consume });
    } catch (err) {
      // It did not settle here, so no record of it is left to release.
      if (err instanceof NativeJobError) recorded = false;
      throw err;
    } finally {
      if (recorded) await release(jobId);
    }
  }

  async function release(jobId) {
    try {
      await channel.request('job_release', { job_id: jobId }, () => undefined);
    } catch (err) {
      if (!absent(err)) await channel.retire();
    }
  }

  // One scan, from its submission until its record is released.
  async function run(projectId, { kind, requestJob }) {
    const reservation = channel.reserve(projectId);
    try {
      const jobId = await channel.admit(projectId, {
        kind: PROJECT_SCAN, project: String(projectId), log: kind, ...(requestJob === null ? {} : { request_job: requestJob }),
      });
      const outcome = await follow(projectId, jobId, (reply) => readProjectScan(reply, { projectId, requestJob }));
      return { ...outcome, jobId };
    } finally {
      reservation.release();
    }
  }

  return {
    /**
     * Scans the project. Resolves with `{ added, updated, removed, total }`,
     * what was left as it is (`held`, `unconfirmed`) and, for a requested
     * reconciliation, `reconciliation`: `{ operationId, acceptance, coverage,
     * projectCoverage }`, as Core established it. The changes of a repeated
     * scan are counted with those of the one it repeats.
     *
     * Throws ProjectScanError for a scan that reconciled nothing,
     * ScanInterruptedError for one never asked for or not repeated, and what
     * the delivery itself refused or lost as it is (NativeJobError,
     * WorkerErrorResponse).
     *
     * @param {number} projectId
     * @param {object} [options]
     * @param {'activity'|'diagnostic'} [options.kind] - of its log record: the
     *   user's own activity, or a diagnostic of the application's
     * @param {number|null} [options.requestJob]
     * @param {AbortSignal|null} [options.signal]
     */
    async scan(projectId, { kind = 'activity', requestJob = null, signal = null } = {}) {
      assertProjectId(projectId);
      if (!LOG_KINDS.has(kind)) throw new TypeError('A project scan is logged as "activity" or "diagnostic".');
      return fenced(fence, projectId, { signal, repeating: null }, () => run(projectId, { kind, requestJob }));
    },
  };
}

// Core decides the timing of the scans in a few milliseconds.
const TIMING_POLL_MS = 3;

/**
 * The application's own project scans, of the database `generation` alone:
 * given to the scan scheduler of the graph that serves it, and to no router.
 * Core refuses each of them in another generation, and none is ever asked for
 * once this graph's fence is closed. Everything here that is over because the
 * graph, the process or its caller (`signal`) is, throws
 * ScanInterruptedError; a scan Core already accepted is then ended, and its
 * job's record released, before that is told.
 *
 * @param {object} deps
 * @param {object} deps.connection - the hosted worker connection
 * @param {string} deps.generation - of the database this graph serves
 * @param {ReturnType<import('./stage4-scan-fence.js').createStage4ScanFence>} deps.fence
 * @param {number} [deps.pollMs] - interval between job status requests
 */
export function createScheduledScanClient({ connection, generation, fence, pollMs = 20 }) {
  if (!connection) throw new Error('createScheduledScanClient requires a worker connection.');
  if (typeof generation !== 'string') throw new Error('createScheduledScanClient requires the generation of its database.');
  if (!fence) throw new Error('createScheduledScanClient requires the fence of the file actions of this process.');
  const channelOf = () => nativeJobChannel(connection);

  // `err` as its caller is told of it: whether the work was over, or failed.
  function told(err, signal) {
    if (err instanceof ScanInterruptedError) return err;
    if (signal?.aborted) return new ScanInterruptedError('it was cancelled');
    if (err?.code === GENERATION_CHANGED && (err instanceof WorkerErrorResponse || err instanceof ProjectScanError)) {
      return new ScanInterruptedError('the database was replaced');
    }
    return err;
  }

  // One operation, from its submission until its record is released: what
  // `consume` takes of its terminal reply, or null where Core made no job.
  async function operate(operation, members, { projectId = null, signal, interval, consume }) {
    const channel = channelOf();
    const reservation = channel.reserve(projectId);
    try {
      const jobId = await channel.admit(projectId, null, {
        type: SCAN_SUBMIT, members: { operation, generation, ...members }, admitted: (reply) => reply.job_id ?? null,
      });
      if (jobId === null) return null;
      const delivery = delivering();
      let ending = null;
      // Its owner ends it, whatever it waits for or does; one that ended by
      // itself meanwhile refuses that, and its result decides.
      const end = () => {
        delivery.cancelRequested = true;
        ending ??= channel.request('job_abandon', { job_id: jobId }, () => undefined).catch(() => {});
      };
      if (signal?.aborted) end();
      else signal?.addEventListener('abort', end, { once: true });
      try {
        const outcome = await channel.follow(delivery, {
          projectId,
          jobId,
          projectOperationCoordinator: null,
          registration: null,
          pollMs: interval,
          consume,
          proceed: SCAN_PROCEED,
          proceedWith: { operation, generation },
          prepare: () => {
            fence.assertOpen(signal);
            return { text: '', paths: 0 };
          },
        });
        if (delivery.refusal !== undefined) throw delivery.refusal;
        return { ...outcome, jobId };
      } finally {
        signal?.removeEventListener('abort', end);
        await ending;
      }
    } finally {
      reservation.release();
    }
  }

  return Object.freeze({
    generation,

    /** The IDs of the projects to scan, every active one, in their order: one snapshot, taken page by page. */
    async listEligibleProjects({ signal = null } = {}) {
      try {
        fence.assertOpen(signal);
        return await channelOf().readPaged(SCAN_READ, { operation: 'eligible_projects', generation }, () => {
          const projects = [];
          return {
            record([, projectId]) {
              assertProjectId(projectId);
              projects.push(projectId);
            },
            end: () => projects,
          };
        }, { signal });
      } catch (err) {
        throw told(err, signal);
      }
    },

    /**
     * Scans one project as a diagnostic of the application's. Resolves with
     * `{ skipped: true }` where the project had a scan queued or running, and
     * no other was made; otherwise with `{ skipped: false }` and what a
     * request's scan tells (createScanClient). Throws what that throws.
     */
    async scanScheduledProject(projectId, { signal = null } = {}) {
      assertProjectId(projectId);
      try {
        const scanned = await fenced(fence, projectId, { signal, repeating: signal }, () => operate('project', { project: String(projectId) }, {
          projectId, signal, interval: pollMs, consume: (reply) => readProjectScan(reply, { projectId, kind: SCHEDULED_SCAN }),
        }));
        return Object.freeze(scanned === null ? { skipped: true } : { skipped: false, ...scanned });
      } catch (err) {
        throw told(err, signal);
      }
    },

    /**
     * Records when the scans were last completed and are next due: ISO
     * timestamps, null for none; what is not named stays as it is.
     */
    async recordScheduleTiming({ lastCompletedAt, nextScheduledAt, signal = null } = {}) {
      try {
        fence.assertOpen(signal);
        const { outcome, refusal, failure } = await operate('schedule', {
          ...(lastCompletedAt === undefined ? {} : { last_completed_at: lastCompletedAt }),
          ...(nextScheduledAt === undefined ? {} : { next_scheduled_at: nextScheduledAt }),
        }, { signal, interval: TIMING_POLL_MS, consume: readScanSchedule });
        if (refusal === GENERATION_CHANGED) throw new ScanInterruptedError('the database was replaced');
        if (outcome !== 'committed') throw new Error(`The timing of the project scans was not recorded (${outcome}${failure === null ? '' : `: ${failure}`}).`);
      } catch (err) {
        throw told(err, signal);
      }
    },
  });
}
