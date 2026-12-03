// The thin native recovery client against a scripted stand-in for the worker
// connection: what it sends, and how it reports what the worker answers; and,
// for a lost reply, against the real supervisor driving the stand-in worker
// (tests/helpers/native-worker-fixture.js). The real worker, scanner and
// database are exercised together by
// tests/native-qualification/recovery-qualify.mjs.
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { NativeRecoveryError, createNativeRecovery } from '../src/native/recovery.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { startNativeWorker } from '../src/native/worker-supervisor.js';

const FIXTURE = fileURLToPath(new URL('./helpers/native-worker-fixture.js', import.meta.url));

const GENERATION = '0123456789abcdef0123456789abcdef';
const OP = 'ab'.repeat(16);

// Answers each request with the next scripted reply for its type, recording
// what was sent; a release is answered unscripted. `close()` is recorded and
// confirms exit once `exit()` is called.
function scriptedWorker(script) {
  const sent = [];
  let exit;
  const exited = new Promise((resolve) => { exit = resolve; });
  return {
    sent,
    exit: () => exit({ code: 0, signal: null }),
    worker: {
      recovery: true,
      exited,
      async close() {
        sent.push({ type: 'close' });
        return exited;
      },
      async jobRequest(type, fields) {
        sent.push({ type, ...fields });
        const next = script[type]?.shift();
        if (next === undefined && type === 'job_release') return job(fields.job_id, 'succeeded');
        if (next === undefined) throw new Error(`unscripted ${type}`);
        return typeof next === 'function' ? next(fields) : next;
      },
    },
  };
}

function client(worker, {
  project = {}, scan, generation = GENERATION, coordinator = createProjectOperationCoordinator(), owned = () => {},
} = {}) {
  const scans = [];
  const recovery = createNativeRecovery({
    worker,
    generation: GENERATION,
    projects: { findById: (id) => (id === 7 ? { id, project_dir: '7-p', status: 'active', archived_at: null, ...project } : undefined) },
    projectOperationCoordinator: coordinator,
    ownershipVerifier: { verifyProject: owned },
    scanner: {
      scanProjectAssets(projectId, options) {
        scans.push({ projectId, options });
        return scan(options.reconcileNativeOperation);
      },
    },
    pendingPaths: { generation: () => generation },
    pollMs: 1,
  });
  return { recovery, scans };
}

const job = (jobId, state, extra = {}) => ({ job_id: jobId, kind: 'recovery', project: '7', state, ...extra });

describe('native recovery client', () => {
  it('binds every request to the project record and reports settlement as the worker does', async () => {
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued'), job(3, 'queued')],
      job_query: [
        job(1, 'running'),
        job(1, 'succeeded', { result: { status: 'checked', native_pass: 'ran' } }),
        job(2, 'failed', { failure: 'refused: no', result: { status: 'refused', reason: 'no' } }),
        job(3, 'failed', { failure: 'the native database cannot be opened' }),
      ],
    });
    const { recovery } = client(worker);
    expect(await recovery.checkAgain(7)).toEqual({
      jobId: 1, state: 'succeeded', refused: false, result: { status: 'checked', native_pass: 'ran' }, failure: null,
    });
    expect(sent[0]).toEqual({
      type: 'job_submit', submission: 1,
      job: { kind: 'recovery', project: '7', scope: { project_id: 7, directory: '7-p', archived: false }, action: 'check' },
    });
    expect(await recovery.keep(7, OP)).toMatchObject({ state: 'failed', refused: true, result: { reason: 'no' } });
    expect(await recovery.acknowledge(7, OP)).toMatchObject({ state: 'failed', refused: false, result: null });
    expect(sent.filter((request) => request.type === 'job_submit').map((request) => request.submission)).toEqual([1, 2, 3]);

    // The archived status is the record's, never a caller's.
    const archived = scriptedWorker({ job_submit: [job(1, 'queued')], job_query: [job(1, 'succeeded')] });
    await client(archived.worker, { project: { status: 'archived', archived_at: '2026-12-01' } }).recovery
      .dispose(7, OP, { ordinal: 0, path: 'a.png', stage: 's', archived: false });
    expect(archived.sent[0].job).toMatchObject({ scope: { archived: true }, path: 'a.png', stage: 's', ordinal: 0 });
    expect(archived.sent[0].job).not.toHaveProperty('archived');
    await expect(recovery.checkAgain(8)).rejects.toMatchObject({ code: 'project_not_found' });
  });

  it('never reports a job whose settlement it did not see as settled, and protects its project until the worker exits', async () => {
    const lost = Object.assign(new Error('worker exited'), { code: 'not_connected' });
    for (const [script, jobId] of [
      // Communication lost while the admitted job runs.
      [{ job_submit: [job(4, 'queued')], job_query: [job(4, 'running'), () => { throw lost; }] }, 4],
      // The submission reply lost: the job may have been admitted, under no known id.
      [{ job_submit: [() => { throw lost; }] }, undefined],
    ]) {
      const scripted = scriptedWorker(script);
      const coordinator = createProjectOperationCoordinator();
      let settledAt = null;
      const pending = client(scripted.worker, { coordinator }).recovery.checkAgain(7)
        .catch((caught) => { settledAt = coordinator.isActive(7); return caught; });
      await vi.waitFor(() => expect(scripted.sent.at(-1)).toEqual({ type: 'close' }));
      // Termination was requested but exit is unconfirmed: the project stays protected.
      await new Promise((resolve) => { setTimeout(resolve, 20); });
      expect(settledAt).toBeNull();
      expect(coordinator.isActive(7)).toBe(true);
      expect(() => coordinator.run(7, () => {})).toThrow(/already in progress/);
      scripted.exit();
      const err = await pending;
      expect(err).toBeInstanceOf(NativeRecoveryError);
      expect(err).toMatchObject({ code: 'interrupted', cause: lost });
      expect(err.jobId).toBe(jobId);
      expect(settledAt).toBe(true);
      await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    }

    // A worker refusal of the submission admitted nothing: no termination is needed.
    const refusal = new WorkerErrorResponse({ type: 'error', id: 1, code: 'capacity_reached', message: 'the waiting queue is full' });
    const refused = scriptedWorker({ job_submit: [() => { throw refusal; }] });
    await expect(client(refused.worker).recovery.checkAgain(7)).rejects.toBe(refusal);
    expect(refused.sent.map((request) => request.type)).toEqual(['job_submit']);
  });

  it('keeps a project protected through the supervisor\'s termination of a worker whose reply was lost', async () => {
    const worker = await startNativeWorker({
      executable: process.execPath,
      leadingArgs: [FIXTURE, 'jobs-recovery-silent'],
      requestTimeoutMs: 200,
      gracefulExitTimeoutMs: 400,
      terminateTimeoutMs: 2000,
      killTimeoutMs: 2000,
      qualifyJobs: {
        inputRoot: path.resolve('/fixture/in'),
        workspaceRoot: path.resolve('/fixture/work'),
        database: { path: path.resolve('/fixture/app.db'), generation: GENERATION },
        recovery: { projectsRoot: path.resolve('/fixture/projects'), nativeRoot: path.resolve('/fixture/native'), rootLabel: 'project' },
      },
    });
    const coordinator = createProjectOperationCoordinator();
    const pending = client(worker, { coordinator }).recovery.checkAgain(7).catch((caught) => caught);
    // The submission timed out and the connection failed; the fixture ignores
    // end of input, so the process is still running.
    await vi.waitFor(() => expect(worker.failure?.code).toBe('request_timeout'));
    expect(worker.exit).toBeNull();
    expect(coordinator.isActive(7)).toBe(true);
    const err = await pending;
    expect(err).toMatchObject({ code: 'interrupted', cause: { code: 'request_timeout' } });
    expect(err).not.toHaveProperty('jobId');
    // Reported only once the existing termination sequence confirmed exit.
    expect(worker.exit).not.toBeNull();
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
  });

  it('verifies the project\'s directory ownership inside its coordination before anything is submitted', async () => {
    const { worker, sent } = scriptedWorker({});
    const coordinator = createProjectOperationCoordinator();
    const mismatch = Object.assign(new Error('Project directory belongs to a different project.'), { code: 'MARKER_MISMATCH' });
    let heldWhileVerifying = null;
    const { recovery } = client(worker, {
      coordinator,
      owned: (project) => { heldWhileVerifying = coordinator.isActive(project.id); throw mismatch; },
    });
    await expect(recovery.checkAgain(7)).rejects.toMatchObject({ code: 'project_not_owned', cause: mismatch });
    await expect(recovery.dispose(7, OP, { ordinal: 0, mode: 'file' })).rejects.toMatchObject({ code: 'project_not_owned' });
    expect(heldWhileVerifying).toBe(true);
    expect(sent).toEqual([]);
    // Records-only requests open no project storage and are not verified.
    const view = scriptedWorker({ recovery_view: [{ page: { entries: [] } }] });
    expect(await client(view.worker, { owned: () => { throw mismatch; } }).recovery.view(7)).toEqual({ entries: [] });
  });

  it('acknowledges archived history without storage while physical actions still require ownership', async () => {
    const unavailable = Object.assign(new Error('Project directory is unavailable.'), { code: 'ROOT_UNAVAILABLE' });
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'succeeded', { result: { status: 'acknowledged' } })],
    });
    const coordinator = createProjectOperationCoordinator();
    const submit = worker.jobRequest;
    let heldWhileSubmitting = null;
    worker.jobRequest = (type, fields) => {
      heldWhileSubmitting ??= coordinator.isActive(7);
      return submit(type, fields);
    };
    const { recovery } = client(worker, {
      coordinator,
      project: { status: 'archived', archived_at: '2026-12-01' },
      owned: () => { throw unavailable; },
    });
    expect(await recovery.acknowledge(7, OP)).toMatchObject({ state: 'succeeded', result: { status: 'acknowledged' } });
    // Bound to the project record, inside the project's coordination.
    expect(heldWhileSubmitting).toBe(true);
    expect(sent[0].job).toEqual({
      kind: 'recovery', project: '7', scope: { project_id: 7, directory: '7-p', archived: true },
      action: 'acknowledge', operation_id: OP,
    });
    await expect(recovery.acknowledge(8, OP)).rejects.toMatchObject({ code: 'project_not_found' });
    for (const physical of [
      () => recovery.checkAgain(7),
      () => recovery.keep(7, OP),
      () => recovery.dispose(7, OP, { ordinal: 0, mode: 'file' }),
      () => recovery.reconcile(7, OP),
      () => recovery.acceptCurrentSituation(7, OP, { obligations: 'c'.repeat(32) }),
    ]) {
      await expect(physical()).rejects.toMatchObject({ code: 'project_not_owned', cause: unavailable });
    }
    expect(sent.filter((request) => request.type === 'job_submit')).toHaveLength(1);
  });

  it('scans between the native request and settlement and settles exactly what the scan covered', async () => {
    const header = {
      operation_id: OP, project_id: 7, root_label: 'project', generation: 'f'.repeat(32), acceptance: false,
      items: 2, accepted: 1, paths: 3,
    };
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued')],
      job_query: [
        job(1, 'succeeded', { result: { status: 'reconciliation', operation_id: OP } }),
        job(2, 'succeeded', { result: { status: 'settled', released: 1, requested: 2, outcome: null } }),
      ],
      recovery_result: [
        { job_id: 1, request: header, offset: 0, items: [{ ordinal: 0, state: 'uncertain', paths: ['a.png', 'src.png'] }], accepted: [], next: 1 },
        { job_id: 1, request: header, offset: 1, items: [{ ordinal: 1, state: 'uncertain', paths: ['b.png'] }],
          accepted: [['unreconciled', 1, 'b.png']], next: null },
      ],
    });
    const { recovery, scans } = client(worker, {
      scan: (request) => ({
        nativeReconciliation: {
          operationId: request.operationId, acceptance: false, project: 'incomplete',
          // `src.png` was not reported, so it settles nothing.
          coverage: [{ path: 'a.png', coverage: 'reconciled' }, { path: 'b.png', coverage: 'held' }],
        },
      }),
    });
    const outcome = await recovery.acceptCurrentSituation(7, OP, { obligations: 'c'.repeat(32) });
    // The exact request, accepted obligations and historical generation included, is what is scanned.
    expect(scans[0].options.reconcileNativeOperation).toEqual({
      operationId: OP, projectId: 7, rootLabel: 'project', generation: 'f'.repeat(32), acceptance: false,
      items: [{ ordinal: 0, state: 'uncertain', paths: ['a.png', 'src.png'] }, { ordinal: 1, state: 'uncertain', paths: ['b.png'] }],
      accepted: [['unreconciled', 1, 'b.png']],
    });
    expect(sent.at(-3).job).toMatchObject({
      action: 'settle', request_job: 1, coverage: 'rih', project_coverage: 'incomplete',
    });
    // The worker held the request through the scan; settled, it is released.
    expect(sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });
    expect(outcome.settlement).toMatchObject({ state: 'succeeded', result: { released: 1, requested: 2 } });
    expect(sent[0].job).toMatchObject({ action: 'accept_current_situation', operation_id: OP, obligations: 'c'.repeat(32) });
  });

  it('settles nothing after a failed scan, a changed database or a refused request', async () => {
    const header = { operation_id: OP, project_id: 7, root_label: 'project', generation: GENERATION, acceptance: true,
      items: 0, accepted: 0, paths: 0 };
    const requested = () => scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'succeeded', { result: { status: 'reconciliation' } })],
      recovery_result: [{ job_id: 1, request: header, offset: 0, items: [], accepted: [], next: null }],
    });
    const failing = requested();
    const scanFailed = await client(failing.worker, { scan: () => { throw new Error('share unavailable'); } }).recovery
      .reconcile(7, OP, { acceptCurrentFiles: true }).catch((caught) => caught);
    expect(scanFailed).toMatchObject({ code: 'scan_failed' });
    expect(failing.sent.filter((request) => request.type === 'job_submit')).toHaveLength(1);
    // An abandoned request is released.
    expect(failing.sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });
    expect(failing.sent[0].job.action).toBe('accept_current_files');

    const restored = requested();
    const { recovery, scans } = client(restored.worker, { generation: 'e'.repeat(32), scan: () => ({}) });
    await expect(recovery.reconcile(7, OP)).rejects.toMatchObject({ code: 'generation_changed' });
    expect(scans).toHaveLength(0);
    expect(restored.sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });

    const refused = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'failed', { failure: 'refused: x', result: { status: 'refused', reason: 'x' } })],
    });
    const outcome = await client(refused.worker, { scan: () => { throw new Error('never'); } }).recovery.reconcile(7, OP);
    expect(outcome).toMatchObject({ request: { refused: true }, scan: null, settlement: null });
    // A refusal retained no request, so nothing is held.
    expect(refused.sent.map((request) => request.type)).toEqual(['job_submit', 'job_query']);
  });

  it('runs one reconciliation of a project at a time, from its request until its release', async () => {
    const header = { operation_id: OP, project_id: 7, root_label: 'project', generation: GENERATION, acceptance: false,
      items: 1, accepted: 0, paths: 1 };
    const page = (jobId) => ({ job_id: jobId, request: header, offset: 0,
      items: [{ ordinal: 0, state: 'uncertain', paths: ['a.png'] }], accepted: [], next: null });
    const settledJob = (jobId) => job(jobId, 'succeeded', { result: { status: 'settled', released: 1, requested: 1, outcome: null } });
    let deliver;
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued'), job(3, 'queued'), job(4, 'queued')],
      job_query: [
        job(1, 'succeeded', { result: { status: 'reconciliation' } }), settledJob(2),
        job(3, 'succeeded', { result: { status: 'reconciliation' } }), settledJob(4),
      ],
      recovery_result: [() => new Promise((resolve) => { deliver = () => resolve(page(1)); }), page(3)],
    });
    const competing = [];
    const { recovery, scans } = client(worker, {
      scan: (request) => {
        if (scans.length === 1) competing.push(recovery.reconcile(7, OP).catch((caught) => caught));
        return { nativeReconciliation: { operationId: request.operationId, acceptance: false, project: 'complete',
          coverage: [{ path: 'a.png', coverage: 'reconciled' }] } };
      },
    });
    const first = recovery.reconcile(7, OP);
    // While the first retrieves its retained request, another of the same
    // project is refused before it submits anything that could displace it.
    await vi.waitFor(() => expect(sent.at(-1)).toEqual({ type: 'recovery_result', job_id: 1, offset: 0 }));
    const sentBefore = sent.length;
    await expect(recovery.acceptCurrentSituation(7, OP, { obligations: 'c'.repeat(32) }))
      .rejects.toMatchObject({ code: 'reconciliation_in_progress' });
    expect(sent).toHaveLength(sentBefore);
    // And while it scans.
    deliver();
    expect(await first).toMatchObject({ settlement: { state: 'succeeded', result: { status: 'settled' } } });
    expect(await competing[0]).toMatchObject({ code: 'reconciliation_in_progress' });
    expect(sent.find((request) => request.type === 'job_submit' && request.job.action === 'settle').job)
      .toMatchObject({ request_job: 1, coverage: 'r' });

    // Once released, the project's next reconciliation proceeds.
    expect(await recovery.reconcile(7, OP)).toMatchObject({ settlement: { state: 'succeeded' } });
    const releases = sent.flatMap((request, index) => (request.type === 'job_release' ? [[request.job_id, index]] : []));
    const nextRequest = sent.findIndex((request) => request.type === 'job_submit' && request.submission === 3);
    expect(releases.map(([jobId]) => jobId)).toEqual([1, 3]);
    expect(releases[0][1]).toBeLessThan(nextRequest);
    expect(scans).toHaveLength(2);
  });

  it('releases every request it abandons, a cancelled or failed one that may hold a retained request included', async () => {
    for (const terminal of [
      // A stop accepted after the request was retained.
      job(1, 'cancelled', { result: { status: 'reconciliation', operation_id: OP } }),
      // A failure to close the store after the request was retained.
      job(1, 'failed', { failure: 'the native database connection did not close', result: { status: 'reconciliation' } }),
    ]) {
      const { worker, sent } = scriptedWorker({ job_submit: [job(1, 'queued')], job_query: [terminal] });
      const { recovery, scans } = client(worker, { scan: () => { throw new Error('never'); } });
      const outcome = await recovery.reconcile(7, OP);
      expect(outcome).toMatchObject({ request: { state: terminal.state, refused: false }, scan: null, settlement: null });
      expect(scans).toHaveLength(0);
      expect(sent.map((request) => request.type)).toEqual(['job_submit', 'job_query', 'job_release']);
      expect(sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });
    }
  });

  it('reads obligations whole and never combines pages of different derivations', async () => {
    const page = (digest, offset, obligations, next) => ({
      operation_id: OP, decision: 'keep', digest, total: 2, offset, obligations, next,
    });
    const whole = scriptedWorker({
      recovery_obligations: [page('a'.repeat(32), 0, [['kept_stage', 0, 's']], 1), page('a'.repeat(32), 1, [['unauthorized', 1, 'x']], null)],
    });
    expect(await client(whole.worker).recovery.obligations(7, OP, 'keep')).toEqual({
      digest: 'a'.repeat(32), obligations: [['kept_stage', 0, 's'], ['unauthorized', 1, 'x']],
    });
    expect(whole.sent.map((request) => request.offset)).toEqual([0, 1]);
    const changed = scriptedWorker({
      recovery_obligations: [page('a'.repeat(32), 0, [['kept_stage', 0, 's']], 1), page('b'.repeat(32), 1, [], null)],
    });
    await expect(client(changed.worker).recovery.obligations(7, OP, 'keep')).rejects.toMatchObject({ code: 'obligations_changed' });
  });
});
