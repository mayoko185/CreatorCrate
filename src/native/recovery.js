/**
 * Thin Node.js client of native recovery (native/creatorcrate-native/src/
 * recovery/job.rs), for the worker's recovery qualification composition
 * only. Nothing in production composes it.
 *
 * Rust decides everything about recovery: which actions the records support,
 * what a pass or an action did, what a confirmation still covers and what a
 * scan's coverage settles. This client only delivers requests, awaits job
 * settlement, returns the worker's authoritative results and, for a
 * reconciliation, runs the existing scanner between the native request and
 * the native settlement. It keeps no recovery state of its own.
 *
 * Authority. A request names its project by identity only; the project's
 * directory and archived status are read from the application's own project
 * record, never taken from a caller, and the worker validates them again.
 * Every recovery job runs inside the project's operation coordination, as
 * native admission for a project must, so no Node.js operation of the
 * project interleaves with it; a composition that runs recovery also gives
 * the project service that coordinator, so the project cannot be renamed,
 * archived or deleted while a job runs. Inside that coordination the record
 * is read and its directory proven to be the project's own (the canonical
 * ownership verification beneath the composition's projects root) before
 * the job is submitted. Records-only requests and acknowledgement open no
 * project storage and are not verified. A reconciliation scan takes that
 * coordination itself; between the native request, the scan and the native
 * settlement the requested paths stay protected, and each step validates the
 * request against the current records again. The worker holds one retained
 * request per project, so this client runs one reconciliation of a project
 * at a time, from its request until its release, and refuses another
 * meanwhile rather than let it displace the active one.
 *
 * Settlement is reported as the worker reports it. A job that the worker
 * refused, failed or stopped is reported so. Once a submission is sent, the
 * project's coordination is released only when the job is seen terminal or
 * the worker process has exited: a lost submission reply or a connection that
 * fails before the job settles ends the worker session, and the client waits
 * for its confirmed exit, however long that takes, before reporting the job
 * as interrupted with its outcome unknown, never as settled. The durable
 * records keep whatever the interrupted job left protected. A failed scan
 * settles nothing.
 */
import { isProjectArchived } from '../services/project-state.js';
import { WorkerErrorResponse } from './worker-protocol.js';

const TERMINAL = new Set(['succeeded', 'failed', 'cancelled']);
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

/**
 * @param {object} deps
 * @param {object} deps.worker - a connection from `startNativeWorker` with
 *   `qualifyJobs.recovery`, dedicated to this client
 * @param {string} deps.generation - the database generation the worker
 *   session was started for
 * @param {{ findById(id: number): object|undefined }} deps.projects - the
 *   application's project records
 * @param {object} deps.projectOperationCoordinator - the coordinator the
 *   composition's project service and scanner also use
 * @param {object} deps.ownershipVerifier - `createProjectDirectoryOwnershipVerifier`
 *   over the projects root the composition granted the worker
 * @param {object} deps.scanner - the asset scanner, composed with
 *   `pendingPaths`
 * @param {object} deps.pendingPaths - `createNativePendingPaths` for the
 *   worker's root label
 * @param {number} [deps.pollMs] - interval between job status requests
 */
export function createNativeRecovery({
  worker, generation, projects, projectOperationCoordinator, ownershipVerifier, scanner, pendingPaths, pollMs = 20,
}) {
  if (!worker?.recovery) throw new Error('createNativeRecovery requires a worker granted the recovery capability.');
  for (const [name, value] of Object.entries({
    generation, projects, projectOperationCoordinator, ownershipVerifier, scanner, pendingPaths,
  })) {
    if (!value) throw new Error(`createNativeRecovery requires ${name}.`);
  }
  let submission = 0;
  // The supervisor carries one request at a time: requests of overlapping
  // calls wait for their turn instead of failing.
  let tail = Promise.resolve();
  function request(type, fields) {
    const sent = tail.then(() => worker.jobRequest(type, fields));
    tail = sent.catch(() => {});
    return sent;
  }
  // Projects with a reconciliation between its request and its release.
  const reconciling = new Set();

  // The project as the application records it, read at dispatch. With
  // `verified`, its directory must also be proven the project's own.
  function scope(projectId, { verified = false } = {}) {
    if (!Number.isSafeInteger(projectId) || projectId <= 0) {
      throw new TypeError('A project ID must be a positive integer.');
    }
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

  // Only the worker's exit proves that a job whose settlement can no longer
  // be observed is not still running. Termination is requested (or, after a
  // connection failure, already under way) and its exit awaited without a
  // deadline: while it cannot be confirmed the project stays protected.
  async function confirmedExit() {
    try {
      return await worker.close();
    } catch {
      return worker.exited;
    }
  }

  async function awaitJob(jobId) {
    for (;;) {
      const reply = await request('job_query', { job_id: jobId });
      if (TERMINAL.has(reply.state)) return reply;
      await new Promise((resolve) => { setTimeout(resolve, pollMs); });
    }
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

  // `verified: false` only for actions that decide on the records alone and
  // touch no storage, so unavailable storage never withholds them.
  function runJob(projectId, fields, { verified = true } = {}) {
    return projectOperationCoordinator.runAsync(projectId, async () => {
      const job = { kind: 'recovery', project: String(projectId), scope: scope(projectId, { verified }), ...fields };
      submission += 1;
      const number = submission;
      let jobId;
      try {
        jobId = (await request('job_submit', { submission: number, job })).job_id;
        return settled(jobId, await awaitJob(jobId));
      } catch (err) {
        // The worker's refusal of a submission admitted nothing.
        if (jobId === undefined && err instanceof WorkerErrorResponse) throw err;
        await confirmedExit();
        const which = jobId === undefined ? `submitted as ${number}, whose admission is unknown,` : jobId;
        throw new NativeRecoveryError(
          'interrupted',
          `Native recovery job ${which} did not report a settlement before the worker exited; what it did is unknown.`,
          { cause: err, jobId },
        );
      }
    });
  }

  // The reconciliation request the job retained, assembled from its pages.
  async function retainedRequest(jobId) {
    const items = [];
    const accepted = [];
    let header = null;
    let offset = 0;
    do {
      const page = await request('recovery_result', { job_id: jobId, offset });
      header ??= page.request;
      items.push(...page.items);
      accepted.push(...page.accepted);
      offset = page.next;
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
  // A later request of the same project would displace the hold, so a second
  // reconciliation is refused until this one has released its own.
  async function reconcile(projectId, fields) {
    if (reconciling.has(projectId)) {
      throw new NativeRecoveryError(
        'reconciliation_in_progress',
        `A reconciliation of project ${projectId} is still in progress; try again once it has finished.`,
      );
    }
    reconciling.add(projectId);
    try {
      const requested = await runJob(projectId, fields);
      // A refusal is retained unheld; any other terminal request may hold a
      // retained request (a stop accepted after it was retained cancels the
      // job, a failure to close the store fails it), so it is released
      // whenever it is not settled here. Releasing an unheld record changes
      // nothing.
      if (requested.refused) return Object.freeze({ request: requested, scan: null, settlement: null });
      try {
        if (requested.state !== 'succeeded' || requested.result?.status !== 'reconciliation') {
          return Object.freeze({ request: requested, scan: null, settlement: null });
        }
        return await scanAndSettle(projectId, requested);
      } finally {
        await request('job_release', { job_id: requested.jobId }).catch(() => {});
      }
    } finally {
      reconciling.delete(projectId);
    }
  }

  async function scanAndSettle(projectId, requested) {
    const reconciliation = await retainedRequest(requested.jobId);
    // The worker writes only the generation it was started for; a scan for
    // another database would lift protection nothing could then settle.
    if (pendingPaths.generation() !== generation) {
      throw new NativeRecoveryError('generation_changed', 'The database is no longer the one the native session writes.');
    }
    let scanned;
    try {
      scanned = scanner.scanProjectAssets(projectId, { reconcileNativeOperation: reconciliation });
    } catch (err) {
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

  return {
    /** One Recovery Details page, records only; `reportsOf` is a check job whose reports enrich it. */
    async view(projectId, { after = null, reportsOf = null } = {}) {
      const fields = { scope: scope(projectId), after };
      if (reportsOf !== null) fields.reports = reportsOf;
      return (await request('recovery_view', fields)).page;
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
        const page = await request('recovery_obligations', { ...fields, offset });
        if (digest !== null && page.digest !== digest) {
          throw new NativeRecoveryError('obligations_changed', 'The obligations changed while they were read; read them again.');
        }
        digest = page.digest;
        obligations.push(...page.obligations);
        offset = page.next;
      } while (offset !== null);
      return Object.freeze({ digest, obligations: Object.freeze(obligations) });
    },

    /** "Check again": the native and legacy recovery passes of the project. */
    checkAgain(projectId) {
      return runJob(projectId, { action: 'check' });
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
