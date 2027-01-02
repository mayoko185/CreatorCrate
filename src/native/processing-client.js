/**
 * Processing as CreatorCrate Core carries it out: Archive, Watermark, Convert,
 * Workflow Prompt and queued Rename. This thin client submits their jobs,
 * delivers what a selected job needs (src/native/job-delivery.js) and presents
 * them as GET /processing/jobs/:id tells them
 * (src/services/processing-job-contract.js). No other implementation of them
 * exists to fall back to.
 *
 * The worker is the authority for admission, ordering, execution, what each job
 * may touch and how it ended. It alone keeps jobs apart, by the paths each
 * reads and writes, so nothing here holds a project or waits for its other
 * work. Every snapshot is read from the worker: the per-job bookkeeping here
 * only correlates public job IDs, carries the submission's planning seam and
 * records what this client asked the worker. It belongs to the process
 * (`createProcessingJobs`), as a job's status is still asked for once a Restore
 * or an authentication change replaced the graph that submitted it.
 *
 * A job is submitted with its kind, project and options alone and waits in the
 * worker's queue. Once selected it waits at its execution gate, still
 * presented as queued, while this client validates the project and builds the
 * specification through the submission's `plan` from the application's
 * current state, then declares and delivers it and authorizes execution. A
 * plan that differs from an earlier preview is delivered as it is now; the
 * worker validates its declared size and paths against its limits, and decides
 * every fact of it again. Until the authorization a cancellation stops the job;
 * afterwards it is refused, as for any running processing job. A stopped job is
 * presented as queued until the worker reports it settled.
 *
 * A report-bearing job (`presentation: 'report'`) is presented by the report
 * the worker publishes of it. Once it settled, its complete result is read
 * through, its report published by the worker and the result acknowledged,
 * which frees what the worker held for it and lets the report be evicted once
 * its room is needed. Until then an authorized job is still presented as
 * running, so a settled one is never seen without what became of its report.
 * A job the worker ended before it recorded or staged anything has none: its
 * reason is told instead (`failureBeforeEffects`).
 *
 * Only a session of the production composition, which gates every job, is
 * served. Once the worker session ends, every request is refused as
 * `native_unavailable` until the server restarts. A submission or status
 * request the delivery channel cannot take now is refused as `native_busy`:
 * temporary, with nothing admitted.
 */
import { randomUUID } from 'node:crypto';
import {
  PROCESSING_FAILURE, PROCESSING_JOB_STATES, clientFailureFor, failureBeforeEffects, logProcessingJobLifecycle,
} from '../services/processing-job-contract.js';
import { isProjectArchived } from '../services/project-state.js';
import {
  NativeJobError, absent, contradicted, nativeJobChannel, overloaded,
} from './job-delivery.js';
import { WorkerErrorResponse } from './worker-protocol.js';

const {
  QUEUED, RUNNING, SUCCEEDED, FAILED, CANCELLED,
} = PROCESSING_JOB_STATES;
const SETTLED = new Set([SUCCEEDED, FAILED, CANCELLED]);
// Where a report-bearing job's complete result is delivered: the worker's own
// report store keeps what is presented of it, so reading it through here
// validates and releases it and keeps nothing.
const REPORTED_BY_WORKER = Object.freeze({
  segment() {}, page() {}, finish() {}, restart() {},
});
// Refusals that pass by themselves and changed nothing: every consumer of the
// session is in use, or the worker has sent a page and not yet put back the
// result's one reader.
const RESULT_BUSY = new Set(['result_consumers', 'result_reading']);
// The approved terminal retention, as the worker retains its own records: the
// correlation of a public ID outlives no record it could still read.
const TERMINAL_RETENTION_MS = 5 * 60 * 1000;
const RETAINED_TERMINAL = 100;
export class NativeProcessingError extends Error {
  constructor(code, message, { cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeProcessingError';
    this.code = code;
  }
}

/**
 * The bookkeeping of the jobs of one process, whichever graph submitted them,
 * and whether any is under way: what replaces the database, and the end of the
 * process, wait for it.
 */
export function createProcessingJobs() {
  const entries = new Map();
  // Finished jobs, oldest first.
  const finished = new Map();
  const underWay = new Set();
  const waiting = new Set();
  let following = null;
  return {
    entries,
    finished,
    /** Accounts for one submission from before its planning until its job ended; returns its end. */
    begin() {
      const one = {};
      underWay.add(one);
      return () => {
        if (!underWay.delete(one) || underWay.size > 0) return;
        for (const resolve of waiting) resolve();
        waiting.clear();
      };
    },
    /** Keeps what `channel` learns of the jobs' reports with them, once for each channel. */
    follow(channel) {
      if (following === channel) return;
      following = channel;
      // Each presented job keeps its own record of its report (summary, result
      // identity, expiry), for as long as the job is presented: bounded by the
      // presented jobs, and never lost to the channel's own bounded index.
      channel.observeReports?.((record) => {
        for (const entry of entries.values()) {
          if (entry.jobId === record.jobId) entry.report = record;
        }
      });
    },
    hasActiveJobs: () => underWay.size > 0,
    waitForIdle: () => (underWay.size === 0 ? Promise.resolve() : new Promise((resolve) => { waiting.add(resolve); })),
  };
}

function assertProjectId(projectId) {
  if (!Number.isSafeInteger(projectId) || projectId <= 0) {
    throw new TypeError('Processing jobs require a positive integer project ID.');
  }
}

function unavailable(cause) {
  return new NativeProcessingError(
    'native_unavailable',
    'Native processing is unavailable; restart the server to use it again.',
    cause === undefined ? {} : { cause },
  );
}

// Temporary overload (CAP-01): nothing was admitted, and it may be asked again.
function busy(cause) {
  return new NativeProcessingError('native_busy', 'Native processing is busy; try again shortly.', { cause });
}

// A failure of a request that admitted nothing, in this client's terms.
function refusal(err) {
  if (overloaded(err)) return busy(err);
  if (err instanceof WorkerErrorResponse) {
    return new NativeProcessingError(err.code, `The native worker refused the job: ${err.message}`, { cause: err });
  }
  if (err instanceof NativeJobError && err.code === 'invalid_request') return err;
  return unavailable(err);
}

// Whether the worker reports a selected job that was never authorized: it
// waits at its gate, or a stop is closing that gate.
function atInitialGate(reply) {
  return reply.state === 'running' && (reply.gate?.state === 'waiting' || reply.gate?.state === 'closed');
}

// Whether a report-bearing job that ran has settled and its result is still
// being taken from the worker.
function reporting(entry, reply) {
  return entry.presentation === 'report' && !entry.done && entry.delivery.authorized && SETTLED.has(reply.state);
}

// The public state of a worker snapshot. A selected job that was never
// authorized has not started, so it stays queued, even once stopped, until
// the worker reports it settled: only that settlement is terminal. A job this
// client refused settles cancelled and is presented as failed.
// Nor did a job that settled in order but whose result tells of a failure do
// what it was submitted for.
function publicState(entry, reply) {
  if (atInitialGate(reply)) return QUEUED;
  if (reporting(entry, reply)) return RUNNING;
  if (reply.state === 'cancelled' && entry.delivery.refusal !== undefined) return FAILED;
  if (reply.state === SUCCEEDED && toldFailure(entry, reply) !== null) return FAILED;
  return reply.state;
}

// The error the retained result of a job that ran tells of, by the
// submission's own `failure`; null for none, and for a job without one.
function toldFailure(entry, reply) {
  if (!entry.failure || !entry.delivery.authorized || (reply.state !== SUCCEEDED && reply.state !== FAILED)) return null;
  return entry.failure(reply.result ?? null);
}

function presentedResult(entry, reply) {
  return entry.present ? entry.present(reply.result ?? null) : null;
}

// A native job that failed or was stopped after it began may have established
// effects, which its retained result describes: they are presented as for a
// success, so the caller sees what was applied, registered or left uncertain.
function settledResult(entry, reply, state) {
  if (state === SUCCEEDED) return presentedResult(entry, reply);
  if ((state === FAILED || state === CANCELLED) && reply.result != null) {
    return presentedResult(entry, reply);
  }
  return null;
}

// A job refused before it began tells its refusal, one whose result tells of a
// failure that, and one the worker ended before it did anything why it did; any
// other failure is presented as a processing failure.
function presentedFailure(entry, reply) {
  const { refusal: refused } = entry.delivery;
  if (refused !== undefined) return clientFailureFor(refused);
  const told = toldFailure(entry, reply);
  if (told !== null) return clientFailureFor(told);
  return entry.beforeEffects ? failureBeforeEffects(reply.failure) : PROCESSING_FAILURE;
}

// The public report state of a job (summary first, EA-15): null for a job
// with no report published here (every job that bears none, and a report not
// yet published); otherwise the authoritative summary its publication
// returned, which outlives the detail, and whether the detail is still
// available or expired. Availability is never inferred from completion.
function publicReport(entry) {
  const record = entry.report;
  if (!record) return null;
  return { state: 'published', summary: record.summary, detail: record.expired ? 'expired' : 'available' };
}

// The counts of a report, as the log keeps them of a job that ended.
function reportedCounts(report) {
  if (!report) return undefined;
  const { outputs, counts } = report.summary;
  const unfinished = outputs - counts.published - counts.replaced - counts.unchanged;
  return {
    outputCount: outputs, publishedCount: counts.published, replacedCount: counts.replaced, unchangedCount: counts.unchanged, unfinishedCount: unfinished,
  };
}

function snapshot(entry, reply) {
  const state = publicState(entry, reply);
  const { completed, total } = reply.progress;
  return {
    id: entry.id,
    projectId: entry.projectId,
    state,
    progress: state === QUEUED || (completed === 0 && total === 0) ? null : { completed, total },
    result: settledResult(entry, reply, state),
    error: state === FAILED ? { ...presentedFailure(entry, reply) } : null,
    report: publicReport(entry),
    planned: state === QUEUED ? null : entry.planned,
    presentation: entry.presentation,
  };
}

/**
 * @param {object} deps
 * @param {object} deps.worker - a production-composition connection from
 *   `startNativeWorker`, shared with the native recovery client
 * @param {{ findById(id: number): object|undefined }} deps.projects
 * @param {object} deps.ownershipVerifier - `createProjectDirectoryOwnershipVerifier`
 *   over the projects root the worker was granted
 * @param {(gate: object) => 'committed'|'refused'|'failed'} [deps.registration] -
 *   attempts a presented registration round and tells how the attempt ended; the
 *   worker settles the round from its receipt alone
 * @param {object} [deps.applicationLogger]
 * @param {number} [deps.pollMs] - interval between job status requests
 * @param {ReturnType<typeof createProcessingJobs>} [deps.jobs] - the process's jobs; its own by default
 * @param {object} [deps.channel] - the job channel over `worker`, made here by default
 */
export function createNativeProcessingClient({
  worker, projects, ownershipVerifier,
  registration = null, applicationLogger = null, pollMs = 20, now = Date.now, channel: given = null, jobs = createProcessingJobs(),
}) {
  if (!worker?.jobs || worker.gated !== true) {
    throw new Error('createNativeProcessingClient requires a production worker, which gates every job.');
  }
  for (const [name, value] of Object.entries({ projects, ownershipVerifier })) {
    if (!value) throw new Error(`createNativeProcessingClient requires ${name}.`);
  }
  // The job channel over `worker`; a given one (tests) must be over it.
  const channel = given ?? nativeJobChannel(worker);
  const { entries, finished } = jobs;
  jobs.follow(channel);
  // Submission reservations neither released nor taken over by a submission,
  // each with the delivery reservation it accounts for.
  const issued = new WeakMap();

  function log(level, event, entry, details) {
    logProcessingJobLifecycle(applicationLogger, level, event, entry, details);
  }

  // A public read or cancellation does not wait for the exit: each outstanding
  // delivery does, until the exit is confirmed.
  function endIfContradicted(err) {
    if (contradicted(err)) channel.retire();
  }

  function prune() {
    const cutoff = now() - TERMINAL_RETENTION_MS;
    for (const [id, finishedAt] of finished) {
      if (finished.size <= RETAINED_TERMINAL && finishedAt > cutoff) break;
      finished.delete(id);
      entries.delete(id);
    }
  }

  function reserve(projectId) {
    assertProjectId(projectId);
    let held;
    try {
      held = channel.reserve(projectId);
    } catch (err) {
      throw overloaded(err) ? busy(err) : unavailable(err);
    }
    const end = jobs.begin();
    return {
      release() {
        const released = held.release();
        end();
        return released;
      },
    };
  }

  // With the job selected at its gate.
  async function prepare(entry) {
    const project = projects.findById(entry.projectId);
    if (!project) throw new NativeProcessingError('project_not_found', `Project ${entry.projectId} does not exist.`);
    if (isProjectArchived(project)) {
      throw new NativeProcessingError('project_archived', 'Archived projects cannot be processed.');
    }
    try {
      ownershipVerifier.verifyProject(project);
    } catch (err) {
      throw new NativeProcessingError('project_not_owned', err.message, { cause: err });
    }
    const planned = await entry.plan({ projectId: entry.projectId, project });
    const text = planned?.specification;
    const paths = planned?.paths ?? 0;
    if (typeof text !== 'string' || !text.isWellFormed()) {
      throw new NativeProcessingError('specification_invalid', 'The planned specification is not well-formed text.');
    }
    if (!Number.isSafeInteger(paths) || paths < 0) {
      throw new NativeProcessingError('specification_invalid', 'The planned specification has no valid affected-path count.');
    }
    entry.planned = planned.planned ?? null;
    return { text, paths };
  }

  // Takes the complete result of a settled report-bearing job from the
  // worker (see the module comment). Whatever is only busy is asked again for
  // as long as the session lasts; a result that cannot be read is given up,
  // so that it never keeps its place in the worker.
  async function takeReport(entry) {
    const { result } = entry.delivery;
    // It ended before it was authorized to do anything of its own.
    if (result === null) return;
    while (result.disposition === 'retained') {
      try {
        await result.consume(REPORTED_BY_WORKER);
      } catch (err) {
        if (result.disposition !== 'retained' || !channel.connected()) throw err;
        if (!overloaded(err) && !RESULT_BUSY.has(err?.code)) {
          await result.surrender();
          throw err;
        }
        await new Promise((resolve) => { setTimeout(resolve, pollMs); });
      }
    }
    entry.beforeEffects = result.report?.state === 'absent';
  }

  async function drive(entry, reservation) {
    const { delivery } = entry;
    const reports = entry.presentation === 'report';
    let settled = null;
    let failure = null;
    const ended = () => {
      if (settled === SUCCEEDED) {
        log('info', 'processing.job.succeeded', entry, { result: reports ? reportedCounts(entry.report) : entry.logged });
      } else if (settled === FAILED) {
        log('error', 'processing.job.failed', entry, { error: failure, ...(reports ? { result: reportedCounts(entry.report) } : {}) });
      } else {
        log('info', 'processing.job.cancelled', entry);
      }
    };
    try {
      // What is kept of the terminal reply is taken here, while it is still
      // charged to the connection's decoding allowance.
      await channel.follow(delivery, {
        projectId: entry.projectId,
        jobId: entry.jobId,
        prepare: () => prepare(entry),
        registration,
        pollMs,
        consume: (reply) => {
          const state = reporting(entry, reply) ? reply.state : publicState(entry, reply);
          if (state === SUCCEEDED && !reports) entry.logged = presentedResult(entry, reply) ?? undefined;
          failure = delivery.refusal ?? toldFailure(entry, reply) ?? reply.failure ?? null;
          settled = state;
        },
      });
      if (reports) await takeReport(entry);
      ended();
    } catch (err) {
      // What became of the job is known and told; only its report is not.
      if (settled !== null) {
        ended();
        log('warn', 'processing.job.report_unavailable', entry, { error: err });
      } else if (err instanceof NativeJobError && err.code === 'not_executed') log('info', 'processing.job.cancelled', entry);
      else log('error', 'processing.job.failed', entry, { error: err });
    } finally {
      entry.plan = null;
      entry.done = true;
      finished.set(entry.id, now());
      reservation.release();
      prune();
    }
  }

  async function admitEntry({
    projectId, operation, assetCount, kind, grant = null, fields, plan, present, failure = null, reservation, presentation = 'result',
  }) {
    if (reservation !== undefined && (!issued.has(reservation) || reservation.projectId !== projectId)) {
      throw new TypeError('reservation must be an active submission reservation for projectId.');
    }
    let held;
    if (reservation === undefined) {
      held = reserve(projectId);
    } else {
      // Taken over without a gap in the accounting; the ticket no longer releases it.
      held = issued.get(reservation);
      issued.delete(reservation);
    }
    let jobId;
    try {
      jobId = await channel.admit(projectId, { kind, project: grant ?? String(projectId), ...fields });
    } catch (err) {
      held.release();
      throw refusal(err);
    }
    const entry = {
      id: randomUUID(),
      projectId,
      operation: typeof operation === 'string' && operation.length > 0 ? operation : null,
      assetCount: Number.isSafeInteger(assetCount) && assetCount >= 0 ? assetCount : null,
      jobId,
      plan,
      present,
      failure,
      presentation,
      // What the plan that was delivered is to make, for its page.
      planned: null,
      // Whether the worker said that it ended the job before anything was done.
      beforeEffects: false,
      done: false,
      cancelRejectedLogged: false,
      delivery: {
        cancelRequested: false,
        authorizing: null,
        authorized: false,
        refusal: undefined,
        release: true,
        onAuthorized: () => log('info', 'processing.job.started', entry),
      },
    };
    entries.set(entry.id, entry);
    log('info', 'processing.job.queued', entry);
    drive(entry, held);
    return entry.id;
  }

  return {
    /**
     * Accounts for a submission from before its planning. `submit` takes it
     * over once, after which only that submission releases what it accounts
     * for; until then, its holder releases it.
     */
    reserveSubmission(projectId) {
      const held = reserve(projectId);
      const ticket = Object.freeze({
        projectId,
        release() {
          const owned = issued.get(ticket);
          if (!owned) return false;
          issued.delete(ticket);
          return owned.release();
        },
      });
      issued.set(ticket, held);
      return ticket;
    },

    /**
     * Submits one processing job and resolves with its public job ID once
     * the worker has admitted it. `fields` are the job's bounded native
     * fields besides its kind and project. `plan({ projectId, project })`
     * builds the detailed specification once the job is selected and resolves
     * with `{ specification, paths, planned }`: well-formed text, the most
     * paths it may affect, which bounds the delivery and is no evidence of the
     * operation's actual footprint, and a few flat facts of what it is to
     * make, which the job's status tells beside its counts.
     * `present` maps the worker's retained result to the public result.
     * `presentation` is the job's presentation contract (EA-10A), fixed
     * here for its whole life: `result` (the default), what `present` makes of
     * its small retained result; or `report`, presented by its bounded report summary and
     * pages and never by a result, so it takes no `present`.
     *
     * `grant` is the engine label of a kind the worker submits under one of
     * its own instead of the project's, since it claims only the paths it
     * concerns. `failure(retained)` gives the error the retained result (null
     * for a lost one) of a job that ran tells of, or null: such a kind settles
     * in order although it refused what was asked, and is presented as failed.
     */
    async submit({
      projectId, operation, assetCount, kind, grant = null, fields = {}, plan, present = null, failure = null, reservation,
      presentation = 'result',
    }) {
      assertProjectId(projectId);
      if (typeof kind !== 'string' || kind === '') throw new TypeError('A native processing job requires a kind.');
      if (fields === null || typeof fields !== 'object' || Array.isArray(fields)
        || Object.hasOwn(fields, 'kind') || Object.hasOwn(fields, 'project')) {
        throw new TypeError('Native job fields must be an object without "kind" or "project".');
      }
      if (typeof plan !== 'function') throw new TypeError('A native processing job requires its planning seam.');
      if (present !== null && typeof present !== 'function') throw new TypeError('present must be a function.');
      if (failure !== null && typeof failure !== 'function') throw new TypeError('failure must be a function.');
      if (grant !== null && (typeof grant !== 'string' || grant === '')) throw new TypeError('grant must be an engine label.');
      if (presentation !== 'result' && presentation !== 'report') {
        throw new TypeError('presentation must be "result" or "report".');
      }
      if (presentation === 'report' && present !== null) {
        throw new TypeError('A report-bearing job is presented by its report, never by present.');
      }
      return admitEntry({
        projectId, operation, assetCount, kind, grant, fields, plan, present, failure, reservation, presentation,
      });
    },

    /** The job as the worker reports it now, in the public contract; null once unknown. */
    async getJob(id) {
      prune();
      const entry = entries.get(id);
      if (!entry) return null;
      if (!channel.connected()) throw unavailable();
      try {
        // Shared with every caller asking now; each consumes the answer
        // into its own presentation.
        return await channel.query(entry.jobId, (reply) => snapshot(entry, reply));
      } catch (err) {
        if (absent(err)) {
          if (entry.done) entries.delete(id);
          return null;
        }
        if (overloaded(err)) throw busy(err);
        endIfContradicted(err);
        throw unavailable(err);
      }
    },

    /**
     * One page of `section` of the job's native report from `cursor`, as
     * `{ section, total, next, summary, body }`, where `body` is the page's
     * report object as JSON bytes (its items never decoded here); null for a
     * job this client does not know. A job whose report was never published
     * here is refused as `report_unavailable`; one the worker no longer
     * retains (evicted or expired once its result was acknowledged) as
     * `report_expired`: this client remembers that it had one, the worker
     * does not.
     */
    async getJobReport(id, { section, cursor = null }) {
      prune();
      const entry = entries.get(id);
      if (!entry) return null;
      const known = entry.report ?? channel.report(entry.jobId);
      if (!known) throw new NativeProcessingError('report_unavailable', 'This job has no report.');
      entry.report ??= known;
      const expired = (cause) => new NativeProcessingError(
        'report_expired', 'This job\'s report is no longer retained.', cause ? { cause } : undefined,
      );
      if (known.expired) throw expired();
      if (!channel.connected()) throw unavailable();
      try {
        const page = await channel.readReport(entry.jobId, { section, cursor }, known);
        return {
          section: page.section, total: page.total, next: page.next, summary: page.summary, body: page.body,
        };
      } catch (err) {
        if ((err instanceof WorkerErrorResponse && err.code === 'report_unknown')
          || (err instanceof NativeJobError && err.code === 'report_expired')) throw expired(err);
        if (err instanceof WorkerErrorResponse && err.code === 'report_cursor') {
          throw new NativeProcessingError('report_cursor', 'The report position is not one of that section.', { cause: err });
        }
        if (overloaded(err)) throw busy(err);
        endIfContradicted(err);
        throw unavailable(err);
      }
    },

    /**
     * Cancels a job that has not been authorized to execute; resolves false
     * for any other. The worker decides: a stop it accepts before the
     * authorization closes the gate for good, and the job is presented as
     * cancelled once the worker reports it settled. While the authorizing
     * page is in flight, the worker's answer to it decides first: accepted,
     * the cancellation is refused and no stop is sent.
     */
    async cancel(id) {
      const entry = entries.get(id);
      if (!entry || entry.done || entry.delivery.cancelRequested) return false;
      const { delivery } = entry;
      if (delivery.authorizing === null && !channel.connected()) throw unavailable();
      // Set before anything is awaited, so no page is delivered after it and
      // a refusal observed after it does not replace the cancellation.
      delivery.cancelRequested = true;
      if (delivery.authorizing !== null && await delivery.authorizing) {
        if (!entry.cancelRejectedLogged) {
          entry.cancelRejectedLogged = true;
          log('warn', 'processing.job.cancel_rejected', entry);
        }
        return false;
      }
      if (entry.done) return false;
      if (!channel.connected()) throw unavailable();
      let stopped;
      try {
        stopped = await channel.request(
          'job_cancel',
          { job_id: entry.jobId },
          (reply) => reply.state === 'cancelled' || (atInitialGate(reply) && reply.stop_requested),
        );
      } catch (err) {
        // Pruned once terminal: the job had already settled, so this stopped nothing.
        if (absent(err)) return false;
        endIfContradicted(err);
        throw unavailable(err);
      }
      return stopped && delivery.refusal === undefined;
    },

    /** Whether a submission of this process, or a job of one, has not ended. */
    hasActiveJobs: jobs.hasActiveJobs,

    waitForIdle: jobs.waitForIdle,

    /**
     * Connected shutdown of the worker session within one budget
     * (`budgetMs`): queued jobs are cancelled, running ones stopped,
     * registration rounds still serviced until every job settles or the
     * worker's deadline passes; resolves by the deadline with the channel's
     * retirement report (job-delivery `shutdown`).
     */
    shutdown(options) {
      return channel.shutdown(options);
    },
  };
}
