// The thin native recovery client against a scripted stand-in for the worker
// connection: what it sends, and how it reports what the worker answers; and,
// for a lost reply, against the real supervisor driving the stand-in worker
// (tests/helpers/native-worker-fixture.js). The real worker, scanner and
// database are exercised together by
// tests/native-qualification/recovery-qualify.mjs.
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { ProjectOperationError } from '../src/services/project-operation-coordinator.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { NativeRecoveryError, createNativeRecovery } from '../src/native/recovery.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NativeWorkerError, startNativeWorker } from '../src/native/worker-supervisor.js';

const FIXTURE = fileURLToPath(new URL('./helpers/native-worker-fixture.js', import.meta.url));

const GENERATION = '0123456789abcdef0123456789abcdef';
const OP = 'ab'.repeat(16);

// Answers each request with the next scripted reply for its type, recording
// what was sent; a release is answered unscripted. A scripted records-only
// reply is the result of a read, accepted first and then retrieved and
// released as the worker's read service answers it. `close()` is recorded
// and confirms exit once `exit()` is called.
function scriptedWorker(script) {
  const sent = [];
  const results = new Map();
  let reads = 0;
  let exit;
  const exited = new Promise((resolve) => { exit = resolve; });
  const worker = {
      state: 'ready',
      recovery: true,
      exited,
      async close() {
        sent.push({ type: 'close' });
        return exited;
      },
      // As the supervisor does: the reply is handed to the caller's consume.
      jobRequest(type, fields, { consume = (reply) => reply } = {}) {
        return worker.answer(type, fields).then((reply) => consume(reply));
      },
      async answer(type, fields) {
        sent.push({ type, ...fields });
        if (type === 'read_query') {
          return { read_id: fields.read_id, state: 'completed', result: results.get(fields.read_id) };
        }
        if (type === 'read_release') {
          results.delete(fields.read_id);
          return { read_id: fields.read_id, state: 'released' };
        }
        const next = script[type]?.shift();
        if (next === undefined && type === 'job_release') return job(fields.job_id, 'succeeded');
        if (next === undefined) throw new Error(`unscripted ${type}`);
        const value = typeof next === 'function' ? next(fields) : next;
        if (type === 'recovery_view' || type === 'recovery_obligations') {
          reads += 1;
          results.set(reads, { type, ...value });
          return { read_id: reads, state: 'pending' };
        }
        return value;
      },
  };
  return {
    sent,
    results,
    exit: () => exit({ code: 0, signal: null }),
    worker,
  };
}

const EMPTY_PAGE = Object.freeze({ processing_restricted: false, entries: [], next: null });

function client(worker, {
  project = {}, scan, generation = GENERATION, owned = () => {}, registration, adopted = false,
} = {}) {
  const scans = [];
  const recovery = createNativeRecovery({
    worker,
    generation: GENERATION,
    projects: { findById: (id) => (id === 7 ? { id, project_dir: '7-p', status: 'active', archived_at: null, ...project } : undefined) },
    ownershipVerifier: { verifyProject: owned },
    scanner: {
      scanProjectAssets(projectId, options) {
        scans.push({ projectId, options });
        return scan(options.reconcileNativeOperation);
      },
    },
    pendingPaths: {
      generation: () => (typeof generation === 'function' ? generation() : generation),
      hasUnsettledAdopted: () => adopted,
    },
    registration,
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

  it('never reports a job whose settlement it did not see as settled, and reports nothing until the worker exits', async () => {
    const lost = Object.assign(new Error('worker exited'), { code: 'not_connected' });
    for (const [script, jobId] of [
      // Communication lost while the admitted job runs.
      [{ job_submit: [job(4, 'queued')], job_query: [job(4, 'running'), () => { throw lost; }] }, 4],
      // The submission reply lost: the job may have been admitted, under no known id.
      [{ job_submit: [() => { throw lost; }] }, undefined],
    ]) {
      const scripted = scriptedWorker(script);
      let exitConfirmed = false;
      let settledAt = null;
      const pending = client(scripted.worker).recovery.checkAgain(7)
        .catch((caught) => { settledAt = exitConfirmed; return caught; });
      await vi.waitFor(() => expect(scripted.sent.at(-1)).toEqual({ type: 'close' }));
      // Termination was requested but exit is unconfirmed: nothing is reported.
      await new Promise((resolve) => { setTimeout(resolve, 20); });
      expect(settledAt).toBeNull();
      expect(nativeJobChannel(scripted.worker).busy()).toBe(true);
      exitConfirmed = true;
      scripted.exit();
      const err = await pending;
      expect(err).toBeInstanceOf(NativeRecoveryError);
      expect(err).toMatchObject({ code: 'interrupted', cause: lost });
      expect(err.jobId).toBe(jobId);
      // Reported only once the exit was confirmed.
      expect(settledAt).toBe(true);
      expect(nativeJobChannel(scripted.worker).busy()).toBe(false);
    }

    // A worker refusal of the submission admitted nothing: no termination is needed.
    const refusal = new WorkerErrorResponse({ type: 'error', id: 1, code: 'malformed_message', message: 'no' });
    const refused = scriptedWorker({ job_submit: [() => { throw refusal; }] });
    await expect(client(refused.worker).recovery.checkAgain(7)).rejects.toBe(refusal);
    expect(refused.sent.map((request) => request.type)).toEqual(['job_submit']);
  });

  it('asks a submission refused for capacity again within its admission wait, then answers it as busy, never as lost', async () => {
    const full = new WorkerErrorResponse({ type: 'error', id: 1, code: 'capacity_reached', message: 'the waiting queue is full' });
    const refuse = () => { throw full; };
    // Accepted on the third attempt, each a new submission number.
    const later = scriptedWorker({ job_submit: [refuse, refuse, job(1, 'queued')], job_query: [job(1, 'succeeded')] });
    expect(await client(later.worker).recovery.checkAgain(7)).toMatchObject({ jobId: 1, state: 'succeeded' });
    expect(later.sent.filter((request) => request.type === 'job_submit').map((request) => request.submission))
      .toEqual([1, 2, 3]);

    // Never accepted within the wait: busy, with nothing admitted and the
    // session kept.
    const never = scriptedWorker({ job_submit: Array.from({ length: 200 }, () => refuse) });
    const started = performance.now();
    const err = await client(never.worker).recovery.checkAgain(7).catch((caught) => caught);
    expect(err).toBeInstanceOf(NativeRecoveryError);
    expect(err).toMatchObject({ code: 'native_busy', cause: full });
    expect(performance.now() - started).toBeGreaterThanOrEqual(1800);
    expect(never.sent.every((request) => request.type === 'job_submit')).toBe(true);
    expect(nativeJobChannel(never.worker).connected()).toBe(true);
    expect(nativeJobChannel(never.worker).busy()).toBe(false);
  });

  it('reports a lost reply only after the supervisor\'s confirmed termination of the worker', async () => {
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
    let reported = false;
    const pending = client(worker).recovery.checkAgain(7).catch((caught) => { reported = true; return caught; });
    // The submission timed out and the connection failed; the fixture ignores
    // end of input, so the process is still running.
    await vi.waitFor(() => expect(worker.failure?.code).toBe('request_timeout'));
    expect(worker.exit).toBeNull();
    expect(reported).toBe(false);
    const err = await pending;
    expect(err).toMatchObject({ code: 'interrupted', cause: { code: 'request_timeout' } });
    expect(err).not.toHaveProperty('jobId');
    // Reported only once the existing termination sequence confirmed exit.
    expect(worker.exit).not.toBeNull();
  });

  it('answers status at once while a Recovery Details read is pending, and releases the read, over the real supervisor', async () => {
    const worker = await startNativeWorker({
      executable: process.execPath,
      leadingArgs: [FIXTURE, 'jobs-recovery-reads'],
      qualifyJobs: {
        inputRoot: path.resolve('/fixture/in'),
        workspaceRoot: path.resolve('/fixture/work'),
        database: { path: path.resolve('/fixture/app.db'), generation: GENERATION },
        recovery: { projectsRoot: path.resolve('/fixture/projects'), nativeRoot: path.resolve('/fixture/native'), rootLabel: 'project' },
      },
    });
    try {
      const { recovery } = client(worker);
      const order = [];
      const viewing = recovery.view(7).then((page) => { order.push('read'); return page; });
      // Another delivery's status is answered while the read is still pending.
      const status = await nativeJobChannel(worker).request('job_query', { job_id: 1 });
      order.push('status');
      expect(status.write).toEqual({ state: 'deferred', reason: 'contention', uncertain: false });
      expect(await viewing).toEqual({ processing_restricted: false, entries: [], next: null });
      expect(order).toEqual(['status', 'read']);
      await vi.waitFor(() => expect(worker.diagnostics().stderr).toContain('fixture: read 1 released'));
    } finally {
      await worker.close();
    }
  });

  it('reports a read the worker failed with its own code, and an acknowledgement that did not commit as the worker settled it', async () => {
    const refused = scriptedWorker({});
    refused.worker.answer = async (type, fields) => {
      refused.sent.push({ type, ...fields });
      if (type === 'recovery_view') return { read_id: 4, state: 'pending' };
      if (type === 'read_query') {
        return { read_id: 4, state: 'failed', error: { code: 'recovery_refused', message: 'not owned' } };
      }
      return { read_id: 4, state: 'released' };
    };
    await expect(client(refused.worker).recovery.view(7)).rejects.toMatchObject({
      name: 'WorkerErrorResponse', code: 'recovery_refused',
    });
    // Released even though it failed.
    expect(refused.sent.map((request) => request.type)).toEqual(['recovery_view', 'read_query', 'read_release']);

    const unsettled = { status: 'unsettled', write: 'uncertain' };
    const { worker } = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'failed', {
        failure: 'the acknowledgement may have been recorded; the records show whether it was', result: unsettled,
      })],
    });
    expect(await client(worker).recovery.acknowledge(7, OP)).toEqual({
      jobId: 1,
      state: 'failed',
      refused: false,
      result: unsettled,
      failure: 'the acknowledgement may have been recorded; the records show whether it was',
    });
  });

  it('verifies the project\'s directory ownership before anything is submitted', async () => {
    const { worker, sent } = scriptedWorker({});
    const mismatch = Object.assign(new Error('Project directory belongs to a different project.'), { code: 'MARKER_MISMATCH' });
    const { recovery } = client(worker, { owned: () => { throw mismatch; } });
    await expect(recovery.checkAgain(7)).rejects.toMatchObject({ code: 'project_not_owned', cause: mismatch });
    await expect(recovery.dispose(7, OP, { ordinal: 0, mode: 'file' })).rejects.toMatchObject({ code: 'project_not_owned' });
    expect(sent).toEqual([]);
    // Records-only requests open no project storage and are not verified.
    const view = scriptedWorker({ recovery_view: [{ page: EMPTY_PAGE }] });
    expect(await client(view.worker, { owned: () => { throw mismatch; } }).recovery.view(7)).toEqual(EMPTY_PAGE);
    // The read was accepted, retrieved and released.
    expect(view.sent.map((request) => request.type)).toEqual(['recovery_view', 'read_query', 'read_release']);
    expect(view.results.size).toBe(0);
  });

  it('in a gated session, validates the project once its job is selected and authorizes nothing it refuses', async () => {
    const token = 'ef'.repeat(16);
    const waiting = (jobId) => job(jobId, 'running', { gate: { state: 'waiting', token, bytes: 0, paths: 0, received: 0 } });
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued')],
      job_query: [
        job(1, 'queued'), waiting(1), waiting(1), job(1, 'succeeded', { result: { status: 'checked' } }),
        waiting(2), waiting(2), job(2, 'cancelled'),
      ],
      job_proceed: [job(1, 'running', { gate: { state: 'authorized' } })],
      job_cancel: [job(2, 'running', { stop_requested: true, gate: { state: 'closed' } })],
    });
    worker.gated = true;
    let owned = () => { sent.push({ type: 'verified' }); };
    const { recovery } = client(worker, { owned: (project) => owned(project) });
    expect(await recovery.checkAgain(7)).toMatchObject({ jobId: 1, state: 'succeeded', result: { status: 'checked' } });
    expect(sent.slice(0, 7).map((request) => request.type)).toEqual([
      'job_submit', 'job_query', 'job_query', 'job_query', 'verified', 'job_proceed', 'job_query',
    ]);
    expect(sent.find((request) => request.type === 'job_proceed')).toEqual({
      type: 'job_proceed', job_id: 1, token, offset: 0, proceed: true,
    });

    // A project no longer owned stops the selected job before it runs.
    const mismatch = Object.assign(new Error('Project directory belongs to a different project.'), { code: 'MARKER_MISMATCH' });
    owned = () => { throw mismatch; };
    await expect(recovery.keep(7, OP)).rejects.toMatchObject({ code: 'project_not_owned', cause: mismatch });
    expect(sent.filter((request) => request.type === 'job_proceed')).toHaveLength(1);
    expect(sent.find((request) => request.type === 'job_cancel')).toEqual({ type: 'job_cancel', job_id: 2 });
  });

  it.each([['gated', true], ['ungated', false]])('hands a finished writer\'s evidence over in a %s session without its storage', async (_, gated) => {
    const token = 'ef'.repeat(16);
    const waiting = job(1, 'running', { gate: { state: 'waiting', token, bytes: 0, paths: 0, received: 0 } });
    const adopted = { status: 'adopted', complete: true, groups: 1, gates: 0, carried_gates: 1, historical: 0, left: 0, left_because: null };
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [...(gated ? [waiting, waiting] : []), job(1, 'succeeded', { result: adopted })],
      job_proceed: [job(1, 'running', { gate: { state: 'authorized' } })],
    });
    worker.gated = gated;
    const owned = vi.fn();
    const { recovery } = client(worker, { owned });
    expect(await recovery.adoptLegacyRecords(7, { hold: 'writer' })).toMatchObject({ state: 'succeeded', result: adopted });
    expect(sent[0].job).toEqual({
      kind: 'recovery', project: '7', scope: { project_id: 7, directory: '7-p', archived: false }, action: 'adopt_legacy', hold: 'writer',
    });
    expect(owned).not.toHaveBeenCalled();
  });

  it('acknowledges archived history without storage while physical actions still require ownership', async () => {
    const unavailable = Object.assign(new Error('Project directory is unavailable.'), { code: 'ROOT_UNAVAILABLE' });
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'succeeded', { result: { status: 'acknowledged' } })],
    });
    const { recovery } = client(worker, {
      project: { status: 'archived', archived_at: '2026-12-01' },
      owned: () => { throw unavailable; },
    });
    expect(await recovery.acknowledge(7, OP)).toMatchObject({ state: 'succeeded', result: { status: 'acknowledged' } });
    // Bound to the project record.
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

  it('sends nothing for a database that was replaced, and authorizes no job it submitted before', async () => {
    const actions = (recovery) => [
      () => recovery.view(7), () => recovery.obligations(7, OP, 'keep'), () => recovery.checkAgain(7), () => recovery.keep(7, OP),
      () => recovery.acknowledge(7, OP), () => recovery.dispose(7, OP, { ordinal: 0, mode: 'file' }), () => recovery.reconcile(7, OP),
      () => recovery.acceptCurrentSituation(7, OP, { obligations: 'c'.repeat(32) }), () => recovery.adoptLegacyRecords(7, { hold: 'h' }),
      () => recovery.processingRestricted(7),
    ];
    for (const generation of ['e'.repeat(32), () => { throw new TypeError('The database connection is not open'); }]) {
      const { worker, sent } = scriptedWorker({});
      const { recovery } = client(worker, { generation });
      for (const act of actions(recovery)) await expect(act()).rejects.toMatchObject({ code: 'generation_changed' });
      expect(sent).toEqual([]);
    }

    const token = 'ef'.repeat(16);
    const waiting = job(1, 'running', { gate: { state: 'waiting', token, bytes: 0, paths: 0, received: 0 } });
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued')], job_query: [waiting, waiting, job(1, 'cancelled')],
      job_cancel: [job(1, 'running', { stop_requested: true, gate: { state: 'closed' } })],
    });
    worker.gated = true;
    const generation = () => (sent.length > 0 ? 'e'.repeat(32) : GENERATION);
    await expect(client(worker, { generation }).recovery.checkAgain(7)).rejects.toMatchObject({ code: 'generation_changed' });
    expect(sent.some((request) => request.type === 'job_proceed')).toBe(false);
    expect(sent.some((request) => request.type === 'job_cancel')).toBe(true);
  });

  it('names its database opaquely, and asks whether processing is restricted only about unsettled adopted records', async () => {
    const free = scriptedWorker({});
    const { recovery } = client(free.worker);
    expect(recovery.database).toMatch(/^[0-9a-f]{32}$/);
    expect(recovery.database).not.toBe(GENERATION);
    expect(await recovery.processingRestricted(7)).toBe(false);
    expect(free.sent).toEqual([]);
    for (const restricted of [true, false]) {
      const asked = scriptedWorker({ recovery_view: [{ page: { ...EMPTY_PAGE, processing_restricted: restricted } }] });
      expect(await client(asked.worker, { adopted: true }).recovery.processingRestricted(7)).toBe(restricted);
    }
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
    expect(sent.at(-4).job).toMatchObject({
      action: 'settle', request_job: 1, coverage: 'rih', project_coverage: 'incomplete',
    });
    // The settlement's own record is released once settled, ending its
    // delivery owner; the worker held the request through the scan and
    // settlement, and it is released last.
    expect(sent.at(-2)).toEqual({ type: 'job_release', job_id: 2 });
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

    // Other work of the project holds its coordination: said so, and the same.
    const occupied = requested();
    const inProgress = new ProjectOperationError('An operation is already in progress.', { code: 'PROJECT_OPERATION_IN_PROGRESS' });
    await expect(client(occupied.worker, { scan: () => { throw inProgress; } }).recovery.reconcile(7, OP))
      .rejects.toMatchObject({ code: 'project_busy', cause: inProgress });
    expect(occupied.sent.filter((request) => request.type === 'job_submit')).toHaveLength(1);
    expect(occupied.sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });

    // The database replaced between the request and its scan: another
    // generation, or the closed connection of the graph a Restore replaced.
    for (const replaced of [() => 'e'.repeat(32), () => { throw new TypeError('The database connection is not open'); }]) {
      const restored = requested();
      const generation = () => (restored.sent.some((request) => request.type === 'recovery_result') ? replaced() : GENERATION);
      const { recovery, scans } = client(restored.worker, { generation, scan: () => ({}) });
      await expect(recovery.reconcile(7, OP)).rejects.toMatchObject({ code: 'generation_changed' });
      expect(scans).toHaveLength(0);
      expect(restored.sent.filter((request) => request.type === 'job_submit')).toHaveLength(1);
      expect(restored.sent.at(-1)).toEqual({ type: 'job_release', job_id: 1 });
    }

    const refused = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'failed', { failure: 'refused: x', result: { status: 'refused', reason: 'x' } })],
    });
    const outcome = await client(refused.worker, { scan: () => { throw new Error('never'); } }).recovery.reconcile(7, OP);
    expect(outcome).toMatchObject({ request: { refused: true }, scan: null, settlement: null });
    // A refusal retained no request, so nothing is held: its record is
    // released only to end its delivery owner, and nothing is scanned.
    expect(refused.sent.map((request) => request.type)).toEqual(['job_submit', 'job_query', 'job_release']);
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
    // project is refused before it submits anything.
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
    // Each settlement's record is released when it settles, before the
    // request it settled; the first request before the next is submitted.
    expect(releases.map(([jobId]) => jobId)).toEqual([2, 1, 4, 3]);
    expect(releases[1][1]).toBeLessThan(nextRequest);
    expect(scans).toHaveLength(2);
  });

  it('stays busy through a reconciliation\'s result pages, scan, settlement and release, and a shutdown waits for all of it', async () => {
    const header = { operation_id: OP, project_id: 7, root_label: 'project', generation: GENERATION, acceptance: false,
      items: 1, accepted: 0, paths: 1 };
    const page = { job_id: 1, request: header, offset: 0,
      items: [{ ordinal: 0, state: 'uncertain', paths: ['a.png'] }], accepted: [], next: null };
    const report = (request) => ({ nativeReconciliation: { operationId: request.operationId, acceptance: false,
      project: 'complete', coverage: [{ path: 'a.png', coverage: 'reconciled' }] } });
    const busy = [];
    let channel;
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued')],
      job_query: [
        job(1, 'succeeded', { result: { status: 'reconciliation' } }),
        job(2, 'succeeded', { result: { status: 'settled', released: 1, requested: 1, outcome: null } }),
      ],
      recovery_result: [() => { busy.push(['result', channel.busy()]); return page; }],
      job_release: Array.from({ length: 2 }, () => (fields) => {
        busy.push([`release ${fields.job_id}`, channel.busy()]);
        return job(fields.job_id, 'succeeded');
      }),
    });
    channel = nativeJobChannel(worker);
    const { recovery } = client(worker, { scan: (request) => { busy.push(['scan', channel.busy()]); return report(request); } });
    expect(await recovery.reconcile(7, OP)).toMatchObject({ settlement: { state: 'succeeded' } });
    expect(sent.map((request) => request.type))
      .toEqual(['job_submit', 'job_query', 'recovery_result', 'job_submit', 'job_query', 'job_release', 'job_release']);
    expect(busy).toEqual([['result', true], ['scan', true], ['release 2', true], ['release 1', true]]);
    expect(channel.busy()).toBe(false);

    // A shutdown during the scan admits no settlement, and retires the
    // session only once the retained request is released.
    const stopping = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [job(1, 'succeeded', { result: { status: 'reconciliation' } })],
      recovery_result: [page],
    });
    let shutdown;
    const { recovery: stoppingRecovery } = client(stopping.worker, {
      scan: (request) => { shutdown = nativeJobChannel(stopping.worker).shutdown(); return report(request); },
    });
    await expect(stoppingRecovery.reconcile(7, OP)).rejects.toMatchObject({ code: 'native_unavailable' });
    stopping.exit();
    await expect(shutdown).resolves.toEqual({
      complete: true,
      exit: { code: 0, signal: null },
      unconfirmed: false,
      incomplete: false,
      // The stand-in never answers the shutdown, and nothing waited for it.
      answered: false,
      retirement: null,
      outstanding: { deliveries: 0, jobs: [], results: [] },
      diagnostics: null,
    });
    expect(stopping.sent.map((request) => request.type))
      .toEqual(['job_submit', 'job_query', 'recovery_result', 'engine_shutdown', 'job_release', 'close']);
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

  it('releases the delivery owner of every job it saw settled, whatever the settlement, and keeps a reconciliation request held until its own release', async () => {
    const owner = (jobId) => String(900 + jobId);
    const issued = (jobId) => job(jobId, 'queued', { owner: owner(jobId) });
    const token = 'ef'.repeat(16);
    const waiting = (jobId) => job(jobId, 'running', { gate: { state: 'waiting', token, bytes: 0, paths: 0, received: 0 } });
    const authorized = (fields) => job(fields.job_id, 'running', { gate: { state: 'authorized' } });
    const presented = (worker) => {
      const requests = [];
      const relay = worker.jobRequest;
      worker.jobRequest = (type, fields, options = {}) => {
        requests.push([type, fields.job_id ?? null, options.owner ?? null]);
        return relay(type, fields, options);
      };
      return requests;
    };
    const { worker } = scriptedWorker({
      job_submit: [1, 2, 3, 4].map(issued),
      job_query: [
        waiting(1), waiting(1), job(1, 'succeeded', { result: { status: 'checked' } }),
        waiting(2), waiting(2), job(2, 'failed', { failure: 'refused: no', result: { status: 'refused', reason: 'no' } }),
        waiting(3), waiting(3), job(3, 'failed', { failure: 'the native database cannot be opened' }),
        waiting(4), waiting(4), job(4, 'cancelled'),
      ],
      job_proceed: [authorized, authorized, authorized],
      // Never authorized: its delivery owner abandons it (NAA-RQ1-D01).
      job_abandon: [job(4, 'running', { stop_requested: true, gate: { state: 'closed' } })],
    });
    worker.gated = true;
    const requests = presented(worker);
    let owned = () => {};
    const { recovery } = client(worker, { owned: (project) => owned(project) });
    const channel = nativeJobChannel(worker);
    expect(await recovery.checkAgain(7)).toMatchObject({ jobId: 1, state: 'succeeded' });
    expect(await recovery.keep(7, OP)).toMatchObject({ jobId: 2, refused: true });
    expect(await recovery.acknowledge(7, OP)).toMatchObject({ jobId: 3, state: 'failed', failure: 'the native database cannot be opened' });
    // Refused at its gate: never authorized, abandoned by its own owner, and
    // released before the refusal is reported.
    owned = () => { throw Object.assign(new Error('Project directory belongs to a different project.'), { code: 'MARKER_MISMATCH' }); };
    await expect(recovery.dispose(7, OP, { ordinal: 0, mode: 'file' })).rejects.toMatchObject({ code: 'project_not_owned' });
    expect(requests.filter(([type]) => type === 'job_abandon')).toEqual([['job_abandon', 4, owner(4)]]);
    expect(requests.some(([type]) => type === 'job_cancel')).toBe(false);
    // Each release presents the job's own owner, once, after the terminal status it settled from.
    for (const jobId of [1, 2, 3, 4]) {
      const mine = requests.filter(([, id]) => id === jobId);
      expect(mine.filter(([type]) => type === 'job_release')).toEqual([['job_release', jobId, owner(jobId)]]);
      expect(mine.at(-1)[0]).toBe('job_release');
      expect(mine.at(-2)[0]).toBe('job_query');
    }
    expect(channel.communication()).toMatchObject({ owned: 0, ownerReservations: 0, peaks: { owned: 1 } });

    // Many settled checks leave no owner behind: the population does not grow.
    const checks = 300;
    const many = scriptedWorker({
      job_submit: Array.from({ length: checks }, (_, index) => issued(index + 1)),
      job_query: Array.from({ length: checks }, () => (fields) => job(fields.job_id, 'succeeded', { result: { status: 'checked' } })),
    });
    const manyRequests = presented(many.worker);
    const manyChannel = nativeJobChannel(many.worker);
    const { recovery: manyRecovery } = client(many.worker);
    const after = [];
    for (let wave = 0; wave < checks / 50; wave += 1) {
      await Promise.all(Array.from({ length: 50 }, () => manyRecovery.checkAgain(7)));
      after.push(manyChannel.communication().owned);
    }
    expect(after).toEqual([0, 0, 0, 0, 0, 0]);
    const releases = manyRequests.filter(([type]) => type === 'job_release');
    expect(releases).toHaveLength(checks);
    expect(releases.every(([, jobId, presentedOwner]) => presentedOwner === owner(jobId))).toBe(true);
    // Each check in flight owns its one job, never more: the worker orders one
    // project's checks by its own grant, so none waits here for another.
    const { peaks } = manyChannel.communication();
    expect(peaks.owned).toBeGreaterThanOrEqual(1);
    expect(peaks.owned).toBeLessThanOrEqual(50);
    expect(peaks.activeOwners).toBeLessThanOrEqual(50);

    // A terminal reconciliation request keeps its owner through the scan; its
    // settlement's owner ends when it settles, the request's at its release.
    const header = { operation_id: OP, project_id: 7, root_label: 'project', generation: GENERATION, acceptance: false,
      items: 1, accepted: 0, paths: 1 };
    const held = scriptedWorker({
      job_submit: [issued(1), issued(2)],
      job_query: [
        job(1, 'succeeded', { result: { status: 'reconciliation' } }),
        job(2, 'succeeded', { result: { status: 'settled', released: 1, requested: 1, outcome: null } }),
      ],
      recovery_result: [{ job_id: 1, request: header, offset: 0,
        items: [{ ordinal: 0, state: 'uncertain', paths: ['a.png'] }], accepted: [], next: null }],
    });
    const heldRequests = presented(held.worker);
    const heldChannel = nativeJobChannel(held.worker);
    const during = [];
    const { recovery: holding } = client(held.worker, {
      scan: (request) => {
        during.push(heldChannel.communication().owned);
        return { nativeReconciliation: { operationId: request.operationId, acceptance: false, project: 'complete',
          coverage: [{ path: 'a.png', coverage: 'reconciled' }] } };
      },
    });
    expect(await holding.reconcile(7, OP)).toMatchObject({ settlement: { state: 'succeeded' } });
    expect(during).toEqual([1]);
    expect(heldRequests.filter(([type]) => type === 'recovery_result')).toEqual([['recovery_result', 1, owner(1)]]);
    expect(heldRequests.filter(([type]) => type === 'job_release')).toEqual([
      ['job_release', 2, owner(2)], ['job_release', 1, owner(1)],
    ]);
    expect(heldChannel.communication()).toMatchObject({ owned: 0 });
  });

  it('keeps the settlement it saw when a release is lost, and the owner whose release is unknown until the worker exits', async () => {
    const lost = scriptedWorker({
      job_submit: [job(1, 'queued', { owner: '901' })],
      job_query: [job(1, 'succeeded', { result: { status: 'checked' } })],
      job_release: [() => { throw new NativeWorkerError('closed', 'the native worker connection was closed'); }],
    });
    let reported = null;
    const pending = client(lost.worker).recovery.checkAgain(7).then((outcome) => { reported = outcome; return outcome; });
    await vi.waitFor(() => expect(lost.sent.at(-1)).toEqual({ type: 'close' }));
    await new Promise((resolve) => { setTimeout(resolve, 20); });
    // Its reservation outlasts the release until the exit is confirmed.
    expect(reported).toBeNull();
    expect(nativeJobChannel(lost.worker).busy()).toBe(true);
    lost.exit();
    expect(await pending).toMatchObject({ jobId: 1, state: 'succeeded', result: { status: 'checked' } });
    // Never taken as released: the owner ends only with the session.
    expect(nativeJobChannel(lost.worker).communication()).toMatchObject({ owned: 1 });
    expect(lost.sent.filter((request) => request.type === 'job_release')).toHaveLength(1);
  });

  it('keeps a reconciliation reserved until the worker confirms its request released or its exit is confirmed', async () => {
    // A cancelled job that reported its request retained holds it still.
    const held = job(1, 'cancelled', { result: { status: 'reconciliation', operation_id: OP } });
    const requested = (release, terminal = held) => scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [terminal],
      job_release: [release],
    });
    const abandoned = { request: { state: 'cancelled' }, scan: null, settlement: null };
    const reject = (err) => () => { throw err; };
    const closed = new NativeWorkerError('closed', 'the native worker connection was closed');
    const denied = new WorkerErrorResponse({ type: 'error', id: 3, code: 'unknown_job', message: 'job 1 was not issued by this worker session' });
    const expired = new WorkerErrorResponse({ type: 'error', id: 3, code: 'job_expired', message: 'job 1 is no longer retained' });
    // Rejected unanswered, the release proves nothing: the worker may still
    // hold the request, so the reservation outlasts it until the exit. A
    // denial, or the expiry of a record the worker reported held, contradicts it.
    for (const [failure, expected] of [
      [closed, abandoned],
      [denied, { code: 'protocol_error', cause: denied }],
      [expired, { code: 'protocol_error', cause: expired, jobId: 1 }],
    ]) {
      const scripted = requested(reject(failure));
      const channel = nativeJobChannel(scripted.worker);
      const { recovery } = client(scripted.worker, { scan: () => { throw new Error('never'); } });
      let settled = false;
      const pending = recovery.reconcile(7, OP).catch((caught) => caught).finally(() => { settled = true; });
      await vi.waitFor(() => expect(scripted.sent.at(-1)).toEqual({ type: 'close' }));
      let idle = false;
      channel.idle().then(() => { idle = true; });
      await new Promise((resolve) => { setTimeout(resolve, 20); });
      expect(channel.busy()).toBe(true);
      expect([idle, settled]).toEqual([false, false]);
      scripted.exit();
      expect(await pending).toMatchObject(expected);
      await vi.waitFor(() => expect(idle).toBe(true));
    }

    // A job that reported no retained request held nothing, so its expired
    // record needs no retirement and the reservation drains.
    const pruned = requested(reject(expired), job(1, 'cancelled'));
    expect(await client(pruned.worker).recovery.reconcile(7, OP)).toMatchObject(abandoned);
    expect(pruned.sent.map((request) => request.type)).toEqual(['job_submit', 'job_query', 'job_release']);
    expect(nativeJobChannel(pruned.worker).busy()).toBe(false);
  });

  it('answers a job\'s registration wait, and reports only how the attempt ended', async () => {
    const gate = {
      state: 'registration', token: 'ab'.repeat(16), operation_id: OP, generation: GENERATION, round: 2, permit_token: 'cd'.repeat(16),
    };
    const waiting = (jobId) => job(jobId, 'running', { gate });
    const checked = (jobId) => job(jobId, 'succeeded', { result: { status: 'checked', registrations: { delivered: 1, committed: 1 } } });
    const { worker, sent } = scriptedWorker({
      job_submit: [job(1, 'queued'), job(2, 'queued'), job(3, 'queued')],
      job_query: [waiting(1), checked(1), waiting(2), checked(2), waiting(3), checked(3)],
      job_registration: [
        job(1, 'running', { gate: { state: 'attempted' } }),
        job(2, 'running', { gate: { state: 'attempted' } }),
        // A stop ended the wait before the report arrived.
        () => { throw new WorkerErrorResponse({ type: 'error', id: 9, code: 'gate_unavailable', message: 'not waiting' }); },
      ],
    });
    const attempts = [];
    const registration = (presented) => {
      attempts.push(presented);
      return attempts.length === 1 ? 'committed' : 'refused';
    };
    const { recovery } = client(worker, { registration });
    expect(await recovery.checkAgain(7)).toMatchObject({ state: 'succeeded', result: { registrations: { committed: 1 } } });
    expect(attempts).toEqual([gate]);
    const reports = () => sent.filter((request) => request.type === 'job_registration');
    expect(reports()).toEqual([{
      type: 'job_registration', job_id: 1, token: gate.token, operation_id: OP, round: 2, attempt: 'committed',
    }]);

    // The retry of a refused round is delivered the same way.
    expect(await recovery.retryRegistration(7, OP)).toMatchObject({ jobId: 2, state: 'succeeded' });
    expect(sent.find((request) => request.type === 'job_submit' && request.submission === 2).job)
      .toEqual({ kind: 'recovery', project: '7', scope: { project_id: 7, directory: '7-p', archived: false },
        action: 'retry_registration', operation_id: OP });
    expect(reports()[1]).toMatchObject({ job_id: 2, attempt: 'refused' });
    // A report the worker no longer waits for is not an interruption.
    expect(await recovery.checkAgain(7)).toMatchObject({ jobId: 3, state: 'succeeded' });
    expect(sent.some((request) => request.type === 'close')).toBe(false);

    // Without a registration, nothing is attempted and the round stays due.
    const bare = scriptedWorker({
      job_submit: [job(1, 'queued')],
      job_query: [waiting(1), checked(1)],
      job_registration: [job(1, 'running', { gate: { state: 'attempted' } })],
    });
    await client(bare.worker).recovery.checkAgain(7);
    expect(bare.sent.find((request) => request.type === 'job_registration')).toMatchObject({ attempt: 'failed' });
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
    expect(whole.sent.filter((request) => request.type === 'recovery_obligations').map((request) => request.offset))
      .toEqual([0, 1]);
    const changed = scriptedWorker({
      recovery_obligations: [
        page('a'.repeat(32), 0, [['kept_stage', 0, 's']], 1), page('b'.repeat(32), 1, [['unauthorized', 1, 'x']], null),
      ],
    });
    await expect(client(changed.worker).recovery.obligations(7, OP, 'keep')).rejects.toMatchObject({ code: 'obligations_changed' });
  });
});
