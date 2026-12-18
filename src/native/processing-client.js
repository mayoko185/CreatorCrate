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
 * `native_unavailable` until the server restarts. A submission or status
 * request the delivery channel cannot take now is refused as `native_busy`:
 * temporary, with nothing admitted.
 */
import { createHash, randomUUID } from 'node:crypto';
import {
  PROCESSING_FAILURE, PROCESSING_JOB_STATES, assertProgress, clientFailureFor, logProcessingJobLifecycle,
} from '../services/processing-job-service.js';
import { isProjectArchived } from '../services/project-state.js';
import {
  NativeJobError, absent, contradicted, nativeJobChannel, overloaded,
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

/**
 * The worker's grant of an enabled Add of `slug` in project `projectId`
 * (`crate::category::creation::grant`): the lowercase hexadecimal SHA-256 of
 * the slug's exact UTF-8 bytes, so it stays within the worker's 128-byte
 * project bound for a slug of any length. A coordination key only: the
 * specification carries the exact slug, and the worker refuses one its grant
 * does not name. `slug` is well-formed text, so its UTF-8 bytes are the ones
 * the worker decodes from the specification.
 */
export function categoryAddGrant(projectId, slug) {
  return `category-create:${projectId}:${createHash('sha256').update(slug, 'utf8').digest('hex')}`;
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
  if (err instanceof NativeJobError && (err.code === 'coordination_held' || err.code === 'invalid_request')) return err;
  return unavailable(err);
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
    report: publicReport(entry),
    presentation: entry.presentation,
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
 * @param {object} [deps.channel] - the job channel over `worker`, made here by default
 */
export function createNativeProcessingClient({
  worker, projects, projectOperationCoordinator, ownershipVerifier,
  registration = null, applicationLogger = null, pollMs = 20, now = Date.now, channel: given = null,
}) {
  if (!worker?.jobs || worker.gated !== true) {
    throw new Error('createNativeProcessingClient requires a production worker, which gates every job.');
  }
  for (const [name, value] of Object.entries({ projects, projectOperationCoordinator, ownershipVerifier })) {
    if (!value) throw new Error(`createNativeProcessingClient requires ${name}.`);
  }
  // The job channel over `worker`; a given one (tests) must be over it.
  const channel = given ?? nativeJobChannel(worker);
  const entries = new Map();
  // Finished jobs, oldest first.
  const finished = new Map();
  // Each presented job keeps its own record of its report (summary, result
  // identity, expiry) once its publication is confirmed, for as long as the
  // job is presented: bounded by the presented jobs, and never lost to the
  // channel's own bounded index.
  channel.observeReports?.((record) => {
    for (const entry of entries.values()) {
      if (entry.jobId === record.jobId) entry.report = record;
    }
  });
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
      throw overloaded(err) ? busy(err) : unavailable(err);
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
      // The terminal reply is consumed here, by its logging, while it is
      // still charged to the connection's decoding allowance.
      await channel.follow(delivery, {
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
        consume: (reply) => {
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
        },
      });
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
    projectId, operation, assetCount, kind, fields, plan, present, execute, reservation, presentation = 'result',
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
      throw refusal(err);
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
      presentation,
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

  /**
   * Admits and follows one category job (`category_catalogue` or
   * `category_create`) under its own `grant`, with no project coordination:
   * its transactions and durable admission alone keep it apart from
   * conflicting work. `plan()` builds the specification once the job is
   * selected. Resolves with `reply.result[key]` of the terminal reply, or
   * null. Every failure tells whether the job can have run:
   * - `native_busy`, `native_unavailable` or a worker refusal: not admitted;
   * - `not_executed`: admitted but never authorized (refused at its gate,
   *   stopped, or the session ended before), so it did nothing;
   * - `outcome_unknown`: authorized, then the delivery lost it; what it did
   *   is unknown and is never asked again here.
   */
  async function deliverCategoryJob({ projectId, kind, grant, key, plan }) {
    const held = reserve(projectId);
    const delivery = {
      cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true,
    };
    try {
      let jobId;
      try {
        jobId = await channel.admit(projectId, { kind, project: grant });
      } catch (err) {
        throw refusal(err);
      }
      let summary;
      try {
        summary = await channel.follow(delivery, {
          projectId,
          jobId,
          projectOperationCoordinator: null,
          consume: (reply) => reply.result?.[key] ?? null,
          prepare: async () => plan(),
          registration,
          pollMs,
        });
      } catch (err) {
        if (!delivery.authorized) {
          throw new NativeProcessingError('not_executed', `The native ${kind} job did not run.`, { cause: err });
        }
        throw new NativeProcessingError(
          'outcome_unknown', `The outcome of the native ${kind} job is unknown.`, { cause: err },
        );
      }
      if (delivery.refusal !== undefined) {
        throw new NativeProcessingError('not_executed', `The native ${kind} job did not run.`, { cause: delivery.refusal });
      }
      return summary;
    } finally {
      held.release();
    }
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
     * `presentation` is the job's presentation contract (EA-10A), fixed
     * here for its whole life: `result` (the default), its outgoing result
     * presentation; or `report`, a permanent report-bearing job, presented
     * by its bounded report summary and pages and never by an outgoing
     * result graph, so it takes no `present`.
     */
    async submit({
      projectId, operation, assetCount, kind, fields = {}, plan, present = null, reservation,
      presentation = 'result',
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
      if (presentation !== 'result' && presentation !== 'report') {
        throw new TypeError('presentation must be "result" or "report".');
      }
      if (presentation === 'report' && present !== null) {
        throw new TypeError('A report-bearing job is presented by its report, never by present.');
      }
      return admitEntry({
        projectId, operation, assetCount, kind, fields, plan, present, execute: null, reservation, presentation,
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

    /**
     * Deletes the directory of category `categoryId` (directory `slug`) of
     * project `projectId` natively and resolves with the worker's retained
     * outcome (`category_deletion` of the job result) once the job settled,
     * or null if it never ran. The job is submitted under the category's own
     * grant and served without the project's coordination, so it waits
     * neither for the project's processing nor for another category; its
     * durable admission decides what conflicts. The worker registers the
     * category's deletion itself (L2); no registration round is presented.
     * The project is validated here once the job is selected, and the worker
     * binds the deletion to the project, its ownership and the category
     * again before anything physical.
     */
    async deleteCategory({ projectId, categoryId, slug }) {
      assertProjectId(projectId);
      if (!Number.isSafeInteger(categoryId) || categoryId <= 0) {
        throw new TypeError('A category deletion requires a positive integer category ID.');
      }
      if (typeof slug !== 'string' || slug === '') throw new TypeError('A category deletion requires its directory.');
      const held = reserve(projectId);
      const delivery = {
        cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true,
      };
      try {
        let jobId;
        try {
          jobId = await channel.admit(projectId, {
            kind: 'category_delete', project: `category:${projectId}:${categoryId}`,
          });
        } catch (err) {
          throw refusal(err);
        }
        const deletion = await channel.follow(delivery, {
          projectId,
          jobId,
          projectOperationCoordinator: null,
          consume: (reply) => reply.result?.category_deletion ?? null,
          prepare: async () => {
            const project = projects.findById(projectId);
            if (!project) throw new NativeProcessingError('project_not_found', `Project ${projectId} does not exist.`);
            if (isProjectArchived(project)) {
              throw new NativeProcessingError('project_archived', 'Archived projects cannot be modified.');
            }
            try {
              ownershipVerifier.verifyProject(project);
            } catch (err) {
              throw new NativeProcessingError('project_not_owned', err.message, { cause: err });
            }
            const text = JSON.stringify({
              scope: { project_id: projectId, directory: project.project_dir, archived: false },
              category: { id: categoryId, slug },
            });
            return { text, paths: 1 };
          },
          registration,
          pollMs,
        });
        if (delivery.refusal !== undefined) throw delivery.refusal;
        return deletion;
      } finally {
        held.release();
      }
    },

    /**
     * Delivers one database-only category catalogue decision of project
     * `projectId` (`category_catalogue`, L3-D2): a rename, disablement,
     * complete-set reorder, adjacent move, project preference or keyed
     * disabled creation, as the typed `specification` names it. Resolves
     * with the worker's retained summary (`category_catalogue` of the job
     * result), or null if the job ended without one. The job is phased and
     * takes no project grant or coordination, so it neither waits for nor
     * holds up any other work. See `deliverCategoryJob` for failures.
     *
     * A keyed disabled creation names its `creation` (`{ ticket,
     * operationType, targetScope, displayName, directorySlug }`): the
     * request's own native authority for the specification's authorizing
     * page is resolved for exactly that creation, and for nothing else.
     */
    async manageCategoryCatalogue({ projectId, specification, creation }) {
      assertProjectId(projectId);
      if (specification === null || typeof specification !== 'object' || specification.project !== projectId) {
        throw new TypeError('A category catalogue specification names its own project.');
      }
      if ((creation !== undefined) !== (specification.operation === 'create_disabled')) {
        throw new TypeError('A keyed disabled creation, and only it, names its creation authority.');
      }
      const text = JSON.stringify(specification);
      return deliverCategoryJob({
        projectId, kind: 'category_catalogue', grant: `category-catalogue:${projectId}`, key: 'category_catalogue',
        plan: () => (creation === undefined ? { text, paths: 0 } : { text, paths: 0, creation }),
      });
    },

    /**
     * Delivers one physical category directory creation of project
     * `projectId` (`category_create`, L3-D1): `{ mode: 'add', displayName,
     * slug }` (an enabled Add, under `categoryAddGrant`) or `{ mode:
     * 'enable', categoryId, slug }` (under its category's own grant).
     * Once the job is selected the project's record supplies the storage
     * binding the worker binds the request to (its directory and archived
     * state); the worker validates the request, binds the project, its
     * ownership and the category again, and decides, creates, registers and
     * settles everything itself. Resolves with the worker's retained summary
     * (`category_create`), or null if the job ended without one.
     */
    async createCategoryDirectory({ projectId, target }) {
      assertProjectId(projectId);
      let creation;
      let grant;
      if (target?.mode === 'add' && typeof target.displayName === 'string' && typeof target.slug === 'string') {
        creation = { mode: 'add', display_name: target.displayName, slug: target.slug };
        grant = categoryAddGrant(projectId, target.slug);
      } else if (target?.mode === 'enable' && Number.isSafeInteger(target.categoryId) && target.categoryId > 0
        && typeof target.slug === 'string') {
        creation = { mode: 'enable', category_id: target.categoryId, slug: target.slug };
        grant = `category-enable:${projectId}:${target.categoryId}`;
      } else {
        throw new TypeError('A category directory creation is an Add or an enablement of one category.');
      }
      return deliverCategoryJob({
        projectId, kind: 'category_create', grant, key: 'category_create',
        plan: () => {
          const project = projects.findById(projectId);
          if (!project) throw new NativeProcessingError('project_not_found', `Project ${projectId} does not exist.`);
          const text = JSON.stringify({
            scope: { project_id: projectId, directory: project.project_dir, archived: isProjectArchived(project) },
            creation,
          });
          return { text, paths: 1 };
        },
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

    /** True while any delivery over this worker, recovery included, is outstanding. */
    hasActiveJobs() {
      return channel.busy();
    },

    waitForIdle() {
      return channel.idle();
    },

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
