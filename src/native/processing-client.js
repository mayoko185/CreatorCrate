/**
 * Thin Node.js client of native processing over the production worker
 * composition. Nothing in production composes it yet.
 *
 * The worker is the authority for admission, ordering, execution, project
 * grants and terminal outcomes; this client submits jobs, delivers what a
 * selected job needs (src/native/job-delivery.js) and presents the worker's
 * snapshots in the existing processing job contract
 * (src/services/processing-job-service.js, GET /processing/jobs/:id). It
 * keeps no job state of its own: every snapshot is read from the worker, and
 * the per-job bookkeeping here only correlates public job IDs, carries the
 * submission's planning seam and records what this client asked the worker.
 *
 * A job is submitted with its kind, project and options alone, without the
 * project's coordination, and waits in the worker's queue. Once selected it
 * waits at its execution gate, still presented as queued, while this client
 * takes the project's coordination, validates the project and builds the
 * specification through the submission's `plan` from the application's
 * current state, then declares and delivers it and authorizes execution. A
 * plan that differs from an earlier preview is delivered as it is now; the
 * worker validates its declared size and paths against its limits. Until
 * the authorization a cancellation stops the job; afterwards it is refused,
 * as for any running processing job. A stopped job is presented as queued
 * until the worker reports it settled.
 *
 * The existing Conversion and Workflow Prompt bodies, until their migration,
 * are submitted the same way as transitional legacy-body jobs
 * (`submitLegacyBody`): the worker admits, orders, selects and grants them
 * as any other job, and once one is authorized at its gate and the worker
 * reports it executing, its existing body runs here inside the project's
 * coordination, exactly as the existing processing queue would run it. Its
 * progress and outcome are reported to the worker, which settles the job;
 * the body's result stays here only to be presented once the worker reports
 * that settlement.
 *
 * Only a session of the production composition, which gates every job, is
 * served. Once the worker session ends, every request is refused as
 * `native_unavailable` until the server restarts.
 */
import { randomUUID } from 'node:crypto';
import {
  PROCESSING_FAILURE, PROCESSING_JOB_STATES, assertProgress, clientFailureFor, logProcessingJobLifecycle,
} from '../services/processing-job-service.js';
import { isProjectArchived } from '../services/project-state.js';
import {
  NativeJobError, absent, contradicted, nativeJobChannel,
} from './job-delivery.js';
import { WorkerErrorResponse } from './worker-protocol.js';

const { QUEUED, SUCCEEDED, FAILED, CANCELLED } = PROCESSING_JOB_STATES;
// The approved terminal retention, as the worker retains its own records: the
// correlation of a public ID outlives no record it could still read.
const TERMINAL_RETENTION_MS = 5 * 60 * 1000;
const RETAINED_TERMINAL = 100;
// The worker's job kind for each operation whose existing body it grants.
const LEGACY_KINDS = Object.freeze({
  convert: 'legacy_convert',
  'workflow-prompt': 'legacy_workflow_prompt',
});

export class NativeProcessingError extends Error {
  constructor(code, message, { cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeProcessingError';
    this.code = code;
  }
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

// Whether the worker reports a selected job that was never authorized: it
// waits at its gate, or a stop is closing that gate.
function atInitialGate(reply) {
  return reply.state === 'running' && (reply.gate?.state === 'waiting' || reply.gate?.state === 'closed');
}

// The public state of a worker snapshot. A selected job that was never
// authorized has not started, so it stays queued, even once stopped, until
// the worker reports it settled: only that settlement is terminal. A job this
// client refused settles cancelled and is presented as failed.
function publicState(entry, reply) {
  if (atInitialGate(reply)) return QUEUED;
  if (reply.state === 'cancelled' && entry.delivery.refusal !== undefined) return FAILED;
  return reply.state;
}

// A legacy body's result is its own return value, presented only once the
// worker reports the job succeeded from its reported outcome.
function presentedResult(entry, reply) {
  if (entry.legacy) return entry.delivery.outcome?.value ?? null;
  return entry.present ? entry.present(reply.result ?? null) : null;
}

// A native job that failed or was stopped after it began may have established
// effects, which its retained result describes: they are presented as for a
// success, so the caller sees what was applied, registered or left uncertain.
function settledResult(entry, reply, state) {
  if (state === SUCCEEDED) return presentedResult(entry, reply);
  if ((state === FAILED || state === CANCELLED) && !entry.legacy && reply.result != null) {
    return presentedResult(entry, reply);
  }
  return null;
}

// As the existing processing queue presents a failed body; any other failure
// is presented as a processing failure.
function presentedFailure(entry) {
  const { outcome } = entry.delivery;
  return outcome?.failed ? clientFailureFor(outcome.error) : PROCESSING_FAILURE;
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
    error: state === FAILED ? { ...presentedFailure(entry) } : null,
  };
}

/**
 * @param {object} deps
 * @param {object} deps.worker - a production-composition connection from
 *   `startNativeWorker`, shared with the native recovery client
 * @param {{ findById(id: number): object|undefined }} deps.projects
 * @param {object} deps.projectOperationCoordinator - the application's coordinator
 * @param {object} deps.ownershipVerifier - `createProjectDirectoryOwnershipVerifier`
 *   over the projects root the worker was granted
 * @param {(gate: object) => 'committed'|'refused'|'failed'} [deps.registration] -
 *   attempts a presented registration round, as `attemptRegistration` over the
 *   application's receipts and its domain registration
 * @param {object} [deps.applicationLogger]
 * @param {number} [deps.pollMs] - interval between job status requests
 */
export function createNativeProcessingClient({
  worker, projects, projectOperationCoordinator, ownershipVerifier,
  registration = null, applicationLogger = null, pollMs = 20, now = Date.now,
}) {
  if (!worker?.jobs || worker.gated !== true) {
    throw new Error('createNativeProcessingClient requires a production worker, which gates every job.');
  }
  for (const [name, value] of Object.entries({ projects, projectOperationCoordinator, ownershipVerifier })) {
    if (!value) throw new Error(`createNativeProcessingClient requires ${name}.`);
  }
  const channel = nativeJobChannel(worker);
  const entries = new Map();
  // Finished jobs, oldest first.
  const finished = new Map();
  // Submission reservations neither released nor taken over by a submission,
  // each with the delivery reservation it accounts for.
  const issued = new WeakMap();

  function log(level, event, entry, details) {
    logProcessingJobLifecycle(applicationLogger, level, event, entry, details);
  }

  // A public read or cancellation holds no coordination, so it does not wait
  // for the exit: each outstanding delivery holds its own until it observes
  // the retirement and the exit is confirmed.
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
    try {
      return channel.reserve(projectId);
    } catch (err) {
      throw unavailable(err);
    }
  }

  // Inside the project's coordination, with the job selected at its gate.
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
    return { text, paths };
  }

  async function drive(entry, reservation) {
    const { delivery, execute } = entry;
    try {
      const reply = await channel.follow(delivery, {
        projectId: entry.projectId,
        jobId: entry.jobId,
        projectOperationCoordinator,
        prepare: () => prepare(entry),
        execute: execute && ((updateProgress) => execute({
          jobId: entry.id,
          updateProgress: (progress) => updateProgress(assertProgress(progress)),
        })),
        registration,
        pollMs,
      });
      const state = publicState(entry, reply);
      if (state === SUCCEEDED) {
        log('info', 'processing.job.succeeded', entry, { result: presentedResult(entry, reply) });
      } else if (state === FAILED) {
        log('error', 'processing.job.failed', entry, {
          error: delivery.refusal ?? delivery.outcome?.error ?? reply.failure ?? null,
        });
      } else {
        log('info', 'processing.job.cancelled', entry);
      }
    } catch (err) {
      if (err instanceof NativeJobError && err.code === 'not_executed') log('info', 'processing.job.cancelled', entry);
      else log('error', 'processing.job.failed', entry, { error: err });
    } finally {
      entry.plan = null;
      entry.execute = null;
      entry.done = true;
      finished.set(entry.id, now());
      reservation.release();
      prune();
    }
  }

  async function admitEntry({
    projectId, operation, assetCount, kind, fields, plan, present, execute, reservation,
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
      jobId = await channel.admit(projectId, { kind, project: String(projectId), ...fields });
    } catch (err) {
      held.release();
      if (err instanceof WorkerErrorResponse) {
        throw new NativeProcessingError(err.code, `The native worker refused the job: ${err.message}`, { cause: err });
      }
      if (err instanceof NativeJobError && (err.code === 'coordination_held' || err.code === 'invalid_request')) throw err;
      throw unavailable(err);
    }
    const started = () => log('info', 'processing.job.started', entry);
    const entry = {
      id: randomUUID(),
      projectId,
      operation: typeof operation === 'string' && operation.length > 0 ? operation : null,
      assetCount: Number.isSafeInteger(assetCount) && assetCount >= 0 ? assetCount : null,
      jobId,
      plan,
      present,
      execute,
      legacy: execute !== null,
      done: false,
      cancelRejectedLogged: false,
      delivery: {
        cancelRequested: false,
        authorizing: null,
        authorized: false,
        refusal: undefined,
        release: true,
        // A legacy body starts once the worker reports it executing.
        onAuthorized: execute === null ? started : null,
        onStarted: execute === null ? null : started,
      },
    };
    entries.set(entry.id, entry);
    log('info', 'processing.job.queued', entry);
    drive(entry, held);
    return entry.id;
  }

  return {
    /**
     * Accounts for a submission from before its planning. `submit` or
     * `submitLegacyBody` takes it over once, after which only that submission releases what it
     * accounts for; until then, its holder releases it.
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
     * builds the detailed specification once the job is selected, inside
     * the project's coordination, and resolves with `{ specification, paths
     * }`: well-formed text and the most paths it may affect, which bounds
     * the delivery and is no evidence of the operation's actual footprint.
     * `present` maps the worker's retained result to the public result.
     */
    async submit({
      projectId, operation, assetCount, kind, fields = {}, plan, present = null, reservation,
    }) {
      assertProjectId(projectId);
      if (typeof kind !== 'string' || kind === '') throw new TypeError('A native processing job requires a kind.');
      // Only submitLegacyBody supplies the body the worker waits on once a
      // legacy-body job executes; without it the job would hold its grants
      // until the session retires.
      if (Object.values(LEGACY_KINDS).includes(kind)) {
        throw new TypeError('A legacy-body job is submitted through submitLegacyBody.');
      }
      if (fields === null || typeof fields !== 'object' || Array.isArray(fields)
        || Object.hasOwn(fields, 'kind') || Object.hasOwn(fields, 'project')) {
        throw new TypeError('Native job fields must be an object without "kind" or "project".');
      }
      if (typeof plan !== 'function') throw new TypeError('A native processing job requires its planning seam.');
      if (present !== null && typeof present !== 'function') throw new TypeError('present must be a function.');
      return admitEntry({
        projectId, operation, assetCount, kind, fields, plan, present, execute: null, reservation,
      });
    },

    /**
     * Submits the existing body of a Conversion or Workflow Prompt job
     * (`operation` `convert` or `workflow-prompt`) as a legacy-body job and
     * resolves with its public job ID once the worker has admitted it.
     * `execute({ jobId, updateProgress })` is that body, with the contract of
     * the existing processing queue's `execute`; it is called only once the
     * worker reports the selected and authorized job executing, inside the
     * project's coordination, after the project was validated and the
     * optional `validate({ projectId, project })` did not refuse it there.
     */
    async submitLegacyBody({
      projectId, operation, assetCount, execute, validate = null, reservation,
    }) {
      assertProjectId(projectId);
      const kind = Object.hasOwn(LEGACY_KINDS, operation) ? LEGACY_KINDS[operation] : null;
      if (kind === null) throw new TypeError('A legacy-body job is a Conversion or Workflow Prompt job.');
      if (typeof execute !== 'function') throw new TypeError('A legacy-body job requires its execute function.');
      if (validate !== null && typeof validate !== 'function') throw new TypeError('validate must be a function.');
      // The worker carries no specification for a legacy body.
      const plan = async (context) => {
        await validate?.(context);
        return { specification: '', paths: 0 };
      };
      return admitEntry({
        projectId, operation, assetCount, kind, fields: {}, plan, present: null, execute, reservation,
      });
    },

    /** The job as the worker reports it now, in the public contract; null once unknown. */
    async getJob(id) {
      prune();
      const entry = entries.get(id);
      if (!entry) return null;
      if (!channel.connected()) throw unavailable();
      let reply;
      try {
        reply = await channel.request('job_query', { job_id: entry.jobId });
      } catch (err) {
        if (absent(err)) {
          if (entry.done) entries.delete(id);
          return null;
        }
        endIfContradicted(err);
        throw unavailable(err);
      }
      return snapshot(entry, reply);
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
      let reply;
      try {
        reply = await channel.request('job_cancel', { job_id: entry.jobId });
      } catch (err) {
        // Pruned once terminal: the job had already settled, so this stopped nothing.
        if (absent(err)) return false;
        endIfContradicted(err);
        throw unavailable(err);
      }
      const stopped = reply.state === 'cancelled' || (atInitialGate(reply) && reply.stop_requested);
      return stopped && delivery.refusal === undefined;
    },

    /** True while any delivery over this worker, recovery included, is outstanding. */
    hasActiveJobs() {
      return channel.busy();
    },

    waitForIdle() {
      return channel.idle();
    },

    /**
     * Connected shutdown of the worker session: queued jobs are cancelled,
     * running ones stopped, registration rounds still serviced until every
     * job settles; resolves with the worker's confirmed exit.
     */
    shutdown() {
      return channel.shutdown();
    },
  };
}
