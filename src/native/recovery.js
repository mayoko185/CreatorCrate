/**
 * Thin Node.js client of native recovery (native/creatorcrate-native/src/
 * recovery/job.rs). The application composes one per graph over its host's
 * session (src/native/connected-recovery.js); qualification composes it over
 * its own sessions.
 *
 * Rust decides everything about recovery: which actions the records support,
 * what a pass or an action did, what a confirmation still covers and what a
 * scan's coverage settles. This client only delivers requests, awaits job
 * settlement, returns the worker's authoritative results and, for a
 * reconciliation, runs the existing scanner between the native request and
 * the native settlement. It keeps no recovery state of its own. Jobs are
 * delivered as src/native/job-delivery.js describes, over the channel it
 * shares with the processing client of the same worker.
 *
 * Authority. A request names its project by identity only; the project's
 * directory and archived status are read from the application's own project
 * record, never taken from a caller, and the worker validates them again.
 * In a gated session the record is read again once the worker has selected
 * the job, must still be the one submitted, and its directory is proven the
 * project's own (the canonical ownership verification beneath the
 * composition's projects root) before the job is authorized. A refusal there
 * stops the job before it runs. In an ungated session, where a selected job
 * runs at once, the project is verified before submitting. Records-only
 * requests and acknowledgement open no project storage and are not verified.
 *
 * No recovery job takes the Node.js project coordination. A job of the
 * project that waits for it at its gate holds the native project grant, the
 * restoration a check entered waits for that grant, and the check would wait
 * for the restoration while holding the coordination: a cycle nothing ends.
 * What separates recovery from other work is the worker's operation
 * ownership and its grant while adopted records are recovered, the
 * pending-path protection every crossing caller reads
 * (src/native/pending-paths.js), and the worker's own examination of the
 * storage it acts on.
 *
 * Generation. A client serves the database it was built for. Every request
 * reads that database's generation first and is refused once it is another,
 * or closed because a Restore replaced it, so nothing begun against one
 * database reaches the next. `database` names it to the browser, opaquely.
 *
 * Reads and decisions. The records-only Recovery Details page and obligations
 * are reads the worker accepts at once and answers later, off its request
 * exchange (job-delivery's `read`); an acknowledgement is a recovery job whose
 * decision the worker's database write owner attempts, reported as the
 * worker settles it, including a write that did not commit (`unsettled`). A
 * reconciliation scan takes the project coordination itself, as every scan
 * does, and is refused at once while other work holds it; between the native
 * request, the scan and the native settlement the requested paths stay
 * protected, and each step validates the request against the current records
 * again. This client runs one reconciliation of a project at a time, from its
 * request until its release, and refuses another meanwhile.
 *
 * Settlement is reported as the worker reports it. A job that the worker
 * refused, failed or stopped is reported so. An action ends only when its job
 * is seen terminal or the worker process has exited: a lost submission reply or a connection that fails before the job
 * settles ends the worker session, and the client waits for its confirmed
 * exit, however long that takes, before reporting the job as interrupted
 * with its outcome unknown, never as settled. The durable records keep
 * whatever the interrupted job left protected. A failed scan settles nothing.
 * Once its settlement is taken, a job's record is released, which ends its
 * delivery owner; a reconciliation request's only after its scan and
 * settlement, or once abandoned.
 * A request the channel could not take now is refused as `native_busy`
 * before anything was admitted, and may be asked again.
 *
 * Registration. A job that must have a registration round registered, a
 * "Check again" that found one due or a retry of a refused one, waits at its
 * gate for it. This client attempts the existing registration transaction
 * (`registration`, see `attemptRegistration`) and reports how the
 * attempt ended; the worker settles the round from the persisted receipt
 * alone. Without `registration`, a round is reported failed unattempted and
 * stays due. Nothing here retries a registration on its own.
 */
import { createHash } from 'node:crypto';
import { isProjectArchived } from '../services/project-state.js';
import { ProjectOperationError } from '../services/project-operation-coordinator.js';
import {
  NativeJobError, absent, contradicted, nativeJobChannel,
} from './job-delivery.js';

// One code per requested path, as the worker reads a settlement's coverage.
// Anything the scan did not report is indeterminate, which settles nothing.
const COVERAGE_CODES = Object.freeze({
  reconciled: 'r', missing: 'm', excluded: 'e', held: 'h', indeterminate: 'i',
});

export class NativeRecoveryError extends Error {
  constructor(code, message, { cause, jobId } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeRecoveryError';
    this.code = code;
    if (jobId !== undefined) this.jobId = jobId;
  }
}

// A delivery failure, in this client's terms.
function recoveryError(err) {
  if (!(err instanceof NativeJobError)) return err;
  return new NativeRecoveryError(err.code, err.message, { cause: err.cause, jobId: err.jobId });
}

/**
 * @param {object} deps
 * @param {object} deps.worker - a connection from `startNativeWorker` granted
 *   the recovery capability: the production composition, or one with
 *   `qualifyJobs.recovery`
 * @param {string} deps.generation - the database generation the worker
 *   session was started for
 * @param {{ findById(id: number): object|undefined }} deps.projects - the
 *   application's project records
 * @param {object} deps.ownershipVerifier - `createProjectDirectoryOwnershipVerifier`
 *   over the projects root the composition granted the worker
 * @param {object} deps.scanner - the asset scanner, composed with
 *   `pendingPaths`
 * @param {object} deps.pendingPaths - `createNativePendingPaths` for the
 *   worker's root label
 * @param {(gate: object) => 'committed'|'refused'|'failed'} [deps.registration] -
 *   attempts the round a job's gate presents, as `attemptRegistration` over
 *   the application's receipts and its domain registration
 * @param {number} [deps.pollMs] - interval between job status requests
 */
export function createNativeRecovery({
  worker, generation, projects, ownershipVerifier, scanner, pendingPaths,
  registration = null, pollMs = 20,
}) {
  if (!worker?.recovery) throw new Error('createNativeRecovery requires a worker granted the recovery capability.');
  for (const [name, value] of Object.entries({
    generation, projects, ownershipVerifier, scanner, pendingPaths,
  })) {
    if (!value) throw new Error(`createNativeRecovery requires ${name}.`);
  }
  const channel = nativeJobChannel(worker);
  const { request, read } = channel;
  const gated = worker.gated === true;
  // Projects with a reconciliation between its request and its release.
  const reconciling = new Set();
  const database = createHash('sha256').update(`native-recovery:${generation}`).digest('hex').slice(0, 32);

  // Refuses once the database is no longer the one this client serves. A
  // Restore closes the connection of the graph it replaces, so a database
  // that cannot be read is one that was replaced.
  function assertServed() {
    let current;
    let cause;
    try {
      current = pendingPaths.generation();
    } catch (err) {
      cause = err;
    }
    if (current !== generation) {
      throw new NativeRecoveryError('generation_changed', 'The database is no longer the one the native session writes.', { cause });
    }
  }

  // The project as the application records it, read at dispatch. With
  // `verified`, its directory must also be proven the project's own.
  function scope(projectId, { verified = false } = {}) {
    if (!Number.isSafeInteger(projectId) || projectId <= 0) {
      throw new TypeError('A project ID must be a positive integer.');
    }
    assertServed();
    const project = projects.findById(projectId);
    if (!project) throw new NativeRecoveryError('project_not_found', `Project ${projectId} does not exist.`);
    if (typeof project.project_dir !== 'string' || project.project_dir === '') {
      throw new NativeRecoveryError('project_directory_invalid', `Project ${projectId} has no stored directory.`);
    }
    if (verified) {
      try {
        ownershipVerifier.verifyProject(project);
      } catch (err) {
        throw new NativeRecoveryError('project_not_owned', err.message, { cause: err });
      }
    }
    return { project_id: projectId, directory: project.project_dir, archived: isProjectArchived(project) };
  }

  // As the worker reports it: `refused` only for a refusal the worker
  // retained; the summary and failure are its own words.
  function settled(jobId, reply) {
    return Object.freeze({
      jobId,
      state: reply.state,
      refused: reply.state === 'failed' && reply.result?.status === 'refused',
      result: reply.result ?? null,
      failure: reply.failure ?? null,
    });
  }

  const recoveryJob = (projectId, submitted, fields) => ({
    kind: 'recovery', project: String(projectId), scope: submitted, ...fields,
  });

  // Gated: once selected, the project is validated and the job authorized
  // with its empty specification. Resolves once the job is terminal, its
  // delivery owner still held.
  async function runSelected(projectId, fields, verified) {
    const submitted = scope(projectId);
    const jobId = await channel.admit(projectId, recoveryJob(projectId, submitted, fields));
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: false };
    const outcome = await channel.follow(delivery, {
      projectId,
      jobId,
      projectOperationCoordinator: null,
      registration,
      pollMs,
      consume: (reply) => settled(jobId, reply),
      prepare: () => {
        const current = scope(projectId, { verified });
        if (current.directory !== submitted.directory || current.archived !== submitted.archived) {
          throw new NativeRecoveryError(
            'project_changed',
            `Project ${projectId} changed after its recovery job was submitted; try again.`,
          );
        }
        return { text: '', paths: 0 };
      },
    });
    return { outcome, refusal: delivery.refusal };
  }

  // Ungated: a selected job runs at once, so the project is verified before
  // submitting.
  async function runAtOnce(projectId, fields, verified) {
    const jobId = await channel.admit(projectId, recoveryJob(projectId, scope(projectId, { verified }), fields));
    const outcome = await channel.followUngated(jobId, {
      registration, pollMs, projectId, consume: (reply) => settled(jobId, reply),
    });
    return { outcome, refusal: undefined };
  }

  // `verified: false` only for actions that decide on the records alone and
  // touch no storage, so unavailable storage never withholds them. Once the
  // job is terminal and its settlement taken, its record holds nothing this
  // client still needs, so its delivery owner is released, unless `holds`:
  // a reconciliation request's record holds the request until its caller
  // releases it. A job refused before it was authorized never ran, so never
  // retained a request, and is released either way. A job that did not
  // settle here (interrupted, or no longer recorded) has no owner left to
  // release: its session was retired, or the record's owner ended with it.
  async function runJob(projectId, fields, { verified = true, holds = false } = {}) {
    let reservation;
    try {
      reservation = channel.reserve(projectId);
      const { outcome, refusal } = gated
        ? await runSelected(projectId, fields, verified)
        : await runAtOnce(projectId, fields, verified);
      if (!holds || refusal !== undefined) await releaseJob(outcome);
      if (refusal !== undefined) throw refusal;
      return outcome;
    } catch (err) {
      throw recoveryError(err);
    } finally {
      reservation?.release();
    }
  }

  // The reconciliation request the job retained, assembled from its pages.
  async function retainedRequest(jobId) {
    const items = [];
    const accepted = [];
    let header = null;
    let offset = 0;
    do {
      // Each page is taken into the assembled request while it is charged.
      offset = await request('recovery_result', { job_id: jobId, offset }, (page) => {
        header ??= page.request;
        items.push(...page.items);
        accepted.push(...page.accepted);
        return page.next;
      });
    } while (offset !== null);
    if (items.length !== header.items || accepted.length !== header.accepted) {
      throw new NativeRecoveryError('protocol_error', `The request of job ${jobId} was not delivered whole.`);
    }
    return Object.freeze({
      operationId: header.operation_id,
      projectId: header.project_id,
      rootLabel: header.root_label,
      generation: header.generation,
      acceptance: header.acceptance,
      items: items.map((item) => ({ ordinal: item.ordinal, state: item.state, paths: [...item.paths] })),
      accepted,
    });
  }

  // Requests the scan, runs it and settles exactly what it covered. The
  // worker holds the request it retained until this releases it, settled or
  // abandoned; a hold left behind by a lost connection ends with the worker.
  // A second reconciliation of the same project is refused until this one has
  // released its own. One
  // reservation spans it all, its result pages, scan, settlement and release
  // included, so the session is never idle between its native jobs; a
  // connected shutdown waits for it without admitting its settlement anew.
  async function reconcile(projectId, fields) {
    if (reconciling.has(projectId)) {
      throw new NativeRecoveryError(
        'reconciliation_in_progress',
        `A reconciliation of project ${projectId} is still in progress; try again once it has finished.`,
      );
    }
    let reservation;
    try {
      reservation = channel.reserve(projectId);
    } catch (err) {
      throw recoveryError(err);
    }
    reconciling.add(projectId);
    try {
      const requested = await runJob(projectId, fields, { holds: true });
      // The worker retains a request only with the job's success, so a
      // stopped, failed or refused job holds none: its release changes nothing
      // in the records and ends its delivery owner. A retained request is
      // released whether or not it is settled here.
      try {
        if (requested.refused || requested.state !== 'succeeded' || requested.result?.status !== 'reconciliation') {
          return Object.freeze({ request: requested, scan: null, settlement: null });
        }
        return await scanAndSettle(projectId, requested);
      } finally {
        await releaseJob(requested);
      }
    } finally {
      reconciling.delete(projectId);
      reservation.release();
    }
  }

  // Releases a settled job's record: its delivery owner ends, and a
  // reconciliation request's hold on the request it retained with it. Only
  // the worker's answer, or its confirmed exit, ends either. A refused,
  // unanswered or unsent release leaves them with the worker, so the session
  // is retired and its exit awaited without a deadline before the job's
  // reservation is released; the outcome already reported stands. A record
  // already pruned held nothing, since a held record never is: the worker
  // holds every reconciliation request it reports retained, whatever the
  // job's terminal state, so only the record of a job that reported none may
  // have expired. A worker denying that it issued the job, or reporting
  // expired one it reported held, contradicts the outcome it reported, which
  // is then not returned.
  async function releaseJob({ jobId, result }) {
    const held = result?.status === 'reconciliation';
    try {
      await request('job_release', { job_id: jobId }, () => undefined);
    } catch (err) {
      if (absent(err) && !held) return;
      await channel.retire();
      if (absent(err)) {
        throw new NativeRecoveryError(
          'protocol_error',
          `The worker reported job ${jobId} expired while it held the request the job retained; the native session was ended.`,
          { cause: err, jobId },
        );
      }
      if (contradicted(err)) {
        throw new NativeRecoveryError(
          'protocol_error',
          `The worker denied issuing job ${jobId}, which it had admitted; the native session was ended.`,
          { cause: err, jobId },
        );
      }
    }
  }

  async function scanAndSettle(projectId, requested) {
    const reconciliation = await retainedRequest(requested.jobId);
    // The worker writes only the generation it was started for; a scan for
    // another database would lift protection nothing could then settle.
    assertServed();
    let scanned;
    try {
      scanned = scanner.scanProjectAssets(projectId, { reconcileNativeOperation: reconciliation });
    } catch (err) {
      if (err instanceof ProjectOperationError && err.code === 'PROJECT_OPERATION_IN_PROGRESS') {
        throw new NativeRecoveryError('project_busy', 'Another operation of the project is in progress, so it was not scanned and nothing was settled.', { cause: err });
      }
      throw new NativeRecoveryError('scan_failed', `The reconciliation scan failed, so nothing was settled: ${err.message}`, { cause: err });
    }
    const report = scanned.nativeReconciliation;
    if (report?.operationId !== reconciliation.operationId) {
      throw new NativeRecoveryError('scan_failed', 'The scan did not report the requested reconciliation.');
    }
    const byPath = new Map(report.coverage.map(({ path, coverage }) => [path, coverage]));
    const coverage = reconciliation.items
      .flatMap((item) => item.paths)
      .map((path) => COVERAGE_CODES[byPath.get(path)] ?? COVERAGE_CODES.indeterminate)
      .join('');
    const settlement = await runJob(projectId, {
      action: 'settle', request_job: requested.jobId, coverage, project_coverage: report.project,
    });
    return Object.freeze({
      request: requested,
      scan: Object.freeze({ project: report.project, coverage: report.coverage }),
      settlement,
    });
  }

  async function view(projectId, { after = null, reportsOf = null } = {}) {
    const fields = { scope: scope(projectId), after };
    if (reportsOf !== null) fields.reports = reportsOf;
    return read('recovery_view', fields, { pollMs, consume: (result) => result.page });
  }

  return {
    /** The opaque name of the database this client serves; another generation has another. */
    database,

    /** One Recovery Details page, records only; `reportsOf` is a check job whose reports enrich it. */
    view,

    /**
     * Whether an adopted checkpoint that names no affected path keeps the
     * project's processing closed until its current files are accepted. The
     * worker decides it, and is asked only about a project that has unsettled
     * adopted records. Such records come only from startup and Restore, never
     * from a writer of this process, so an answer holds for its request.
     */
    async processingRestricted(projectId) {
      assertServed();
      if (!pendingPaths.hasUnsettledAdopted(projectId)) return false;
      return (await view(projectId)).processing_restricted === true;
    },

    /**
     * What a legacy Keep (`keep`) or "Accept current situation" (`accept`)
     * would relinquish now, whole, with the digest a confirmation names.
     * Pages derived from different records are never combined.
     */
    async obligations(projectId, operationId, decision) {
      const fields = { scope: scope(projectId), operation_id: operationId, decision };
      const obligations = [];
      let digest = null;
      let offset = 0;
      do {
        offset = await read('recovery_obligations', { ...fields, offset }, {
          pollMs,
          consume: (page) => {
            if (digest !== null && page.digest !== digest) {
              throw new NativeRecoveryError('obligations_changed', 'The obligations changed while they were read; read them again.');
            }
            digest = page.digest;
            obligations.push(...page.obligations);
            return page.next;
          },
        });
      } while (offset !== null);
      return Object.freeze({ digest, obligations: Object.freeze(obligations) });
    },

    /** "Check again": the native and legacy recovery passes of the project. */
    checkAgain(projectId) {
      return runJob(projectId, { action: 'check' });
    },

    /** Requests a refused registration round again, unchanged, then passes that operation alone again. */
    retryRegistration(projectId, operationId) {
      return runJob(projectId, { action: 'retry_registration', operation_id: operationId });
    },

    /** Keeps the operation; a legacy one names the digest of its presented obligations. */
    keep(projectId, operationId, { obligations } = {}) {
      return runJob(projectId, {
        action: 'keep', operation_id: operationId, ...(obligations === undefined ? {} : { obligations }),
      });
    },

    /** Records only: available whatever the state of the project's storage. */
    acknowledge(projectId, operationId) {
      return runJob(projectId, { action: 'acknowledge', operation_id: operationId }, { verified: false });
    },

    /**
     * Hands over the recovery evidence the outgoing processing writer that had
     * `hold` on the project's gate left, once it finished. The worker checks
     * the gate itself in each transaction and refuses while another writer
     * holds it, or where its composition leaves the evidence with this
     * application.
     */
    adoptLegacyRecords(projectId, { hold }) {
      return runJob(projectId, { action: 'adopt_legacy', hold }, { verified: false });
    },

    /** A native disposal names its `mode`; a legacy one the `path` and `stage` it confirms. */
    dispose(projectId, operationId, { ordinal, mode, path, stage }) {
      const target = mode === undefined ? { path, stage } : { mode };
      return runJob(projectId, { action: 'dispose', operation_id: operationId, ordinal, ...target });
    },

    /** The scanner reconciliation of an adopted operation, or "Accept current files". */
    reconcile(projectId, operationId, { acceptCurrentFiles = false } = {}) {
      return reconcile(projectId, {
        action: acceptCurrentFiles ? 'accept_current_files' : 'reconcile', operation_id: operationId,
      });
    },

    /** "Accept current situation", confirming the digest of the presented obligations. */
    acceptCurrentSituation(projectId, operationId, { obligations }) {
      return reconcile(projectId, {
        action: 'accept_current_situation', operation_id: operationId, obligations,
      });
    },
  };
}
