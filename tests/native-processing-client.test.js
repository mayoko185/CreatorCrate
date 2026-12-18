// The thin native processing client against a stand-in for a production
// worker session: the engine's job lifecycle and execution gate as the
// protocol reports them, moved on by each test, with every request recorded.
// As in the worker, a stop at a waiting gate leaves the job running until
// its execution thread settles it (`settle`).
import { describe, expect, it, vi } from 'vitest';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { createNativeProcessingClient } from '../src/native/processing-client.js';
import { runWithRequestAuthority } from '../src/native/request-authority.js';
import { WorkerErrorResponse, encodeFrame, jobRequestMessage } from '../src/native/worker-protocol.js';
import { NativeWorkerError } from '../src/native/worker-supervisor.js';
import { PROCESSING_RECOVERY_REQUIRED_FAILURE } from '../src/services/processing-job-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';

const OP = 'ab'.repeat(16);
const GENERATION = '0123456789abcdef0123456789abcdef';
const PERMIT = 'cd'.repeat(16);
const SPEC = '{"items":["a.png","b.png"]}';
const token = (id) => `${'0'.repeat(16)}${id.toString(16).padStart(16, '0')}`;
const refusal = (code) => new WorkerErrorResponse({ code, message: code, id: 0 });

// With `owners`, a correlated session: each admission issues its delivery
// owner, and `job_abandon` by that owner ends a job whose execution was not
// accepted, as the worker's `Engine::abandon` does.
function fakeWorker({ specificationBytes = 32 << 20, owners = false } = {}) {
  const sent = [];
  const jobs = new Map();
  const denied = new Set();
  let next = 1;
  let exit;
  const exited = new Promise((resolve) => { exit = resolve; });
  const snapshot = (id) => {
    const job = jobs.get(id);
    return {
      job_id: id, kind: job.kind, project: job.project, state: job.state,
      stop_requested: job.state === 'running' && job.stop, progress: job.progress ?? { completed: 0, total: 0 },
      ...(job.gate ? { gate: { ...job.gate } } : {}),
      ...(job.result ? { result: job.result } : {}),
    };
  };
  // A stop cancels a queued job; a selected one keeps its grants until it settles.
  const stop = (job) => {
    if (job.state === 'queued') job.state = 'cancelled';
    if (job.state === 'running') job.stop = true;
  };
  const worker = {
    state: 'ready',
    jobs: true,
    recovery: true,
    gated: true,
    exited,
    failure: null,
    async close() {
      sent.push({ type: 'close' });
      worker.state = 'closed';
      return exited;
    },
    refuseSubmit: null,
    // As the supervisor does: the reply is handed to the caller's consume.
    jobRequest(type, fields, { consume = (reply) => reply, owner } = {}) {
      return worker.answer(type, fields, owner).then((reply) => consume(reply));
    },
    async answer(type, fields, owner) {
      // As the supervisor does, a request that cannot be encoded is refused unwritten.
      try {
        encodeFrame(jobRequestMessage(1, type, fields));
      } catch (err) {
        throw Object.assign(new NativeWorkerError('invalid_request', err.message, { cause: err }), { sent: false });
      }
      sent.push(owner === undefined ? { type, ...fields } : { type, ...fields, owner });
      if (worker.failure) throw worker.failure;
      // A request written whose reply is lost.
      if (worker.failOn?.has(type)) throw new NativeWorkerError('closed', 'connection lost');
      const job = jobs.get(fields.job_id);
      if (type === 'job_submit') {
        if (worker.refuseSubmit) throw refusal(worker.refuseSubmit);
        jobs.set(next, { kind: fields.job.kind, project: fields.job.project, state: 'queued', stop: false, received: '' });
        next += 1;
        return owners ? { ...snapshot(next - 1), owner: String(900 + next - 1) } : snapshot(next - 1);
      }
      if (type === 'job_abandon') {
        if (!owners) throw refusal('unsupported_message');
        if (owner !== String(900 + fields.job_id)) throw refusal(owner === undefined ? 'owner_required' : 'owner_unknown');
        if (job && !['waiting', 'closed', undefined].includes(job.gate?.state)) throw refusal('execution_accepted');
      }
      if (type === 'engine_shutdown') {
        for (const each of jobs.values()) stop(each);
        return { admission: 'stopping' };
      }
      // As the worker tells a record pruned once terminal from an ID it never issued.
      if (!job) throw refusal(fields.job_id > 0 && fields.job_id < next ? 'job_expired' : 'unknown_job');
      if (denied.has(fields.job_id)) throw refusal('unknown_job');
      if (type === 'job_cancel' || type === 'job_abandon') stop(job);
      if (type === 'job_proceed') {
        if (fields.proceed && worker.refusePage) throw refusal(worker.refusePage);
        if (job.stop || job.gate?.state !== 'waiting') throw refusal('gate_unavailable');
        if (fields.token !== job.gate.token) throw refusal('gate_mismatch');
        const { specification } = fields;
        if (specification && job.gate.bytes !== undefined) throw refusal('specification_declared');
        if (specification && specification.bytes > specificationBytes) throw refusal('limit_exceeded');
        if (!specification && job.gate.bytes === undefined && (fields.data || !fields.proceed)) {
          throw refusal('specification_undeclared');
        }
        if (fields.offset !== Buffer.byteLength(job.received)) throw refusal('specification_out_of_order');
        const declared = specification ?? { bytes: job.gate.bytes ?? 0, paths: job.gate.paths ?? 0 };
        job.received += fields.data ?? '';
        Object.assign(job.gate, { ...declared, received: Buffer.byteLength(job.received) });
        if (fields.proceed) {
          if (job.gate.received !== job.gate.bytes) throw refusal('specification_incomplete');
          job.declared = declared;
          job.gate = { state: 'authorized' };
        }
      }
      if (type === 'job_registration') {
        if (job.gate?.state !== 'registration') throw refusal('gate_unavailable');
        job.gate = { state: 'attempted' };
      }
      if (type === 'job_report') {
        if (job.gate?.state !== 'executing') throw refusal('gate_unavailable');
        if (fields.token !== job.gate.token) throw refusal('gate_mismatch');
        if (fields.progress) job.progress = { ...fields.progress };
        if (fields.outcome) Object.assign(job, { outcome: fields.outcome, gate: { state: 'reported' } });
      }
      return snapshot(fields.job_id);
    },
  };
  return {
    worker,
    sent,
    jobs,
    exit: () => exit({ code: 0, signal: null }),
    select(id) {
      Object.assign(jobs.get(id), { state: 'running', gate: { state: 'waiting', token: token(id), received: 0 } });
    },
    // The execution thread settles a job stopped at its gate.
    settle(id) {
      Object.assign(jobs.get(id), { state: 'cancelled', gate: { state: 'closed' } });
    },
    // The authorized job's body presents its legacy body as executing.
    execute(id) {
      jobs.get(id).gate = { state: 'executing', token: token(id) };
    },
    present(id, round) {
      jobs.get(id).gate = { state: 'registration', token: token(id), ...round };
    },
    finish(id, state, result) {
      Object.assign(jobs.get(id), { state, gate: { state: 'authorized' }, result });
    },
    // The terminal retention removes a settled record before it was observed.
    prune(id) {
      jobs.delete(id);
    },
    // A worker contradicting its own admission: it denies issuing the job.
    deny(id) {
      denied.add(id);
    },
  };
}

// Holds each request of `type` until the returned release functions run it.
function deferred(fake, type) {
  const held = [];
  const relay = fake.worker.jobRequest;
  fake.worker.jobRequest = (requestType, fields, options) => {
    if (requestType !== type) return relay(requestType, fields, options);
    return new Promise((resolve) => { held.push(() => resolve(relay(requestType, fields, options))); });
  };
  return held;
}

// Records whether the project's coordination was held at each request.
function observed(fake, coordinator) {
  const held = [];
  const relay = fake.worker.jobRequest;
  fake.worker.jobRequest = (type, fields, options) => {
    held.push([type, coordinator.isActive(7)]);
    return relay(type, fields, options);
  };
  return held;
}

function processing(fake, { coordinator, owned = () => {}, registration, events = [] } = {}) {
  const log = (entry) => events.push(entry.event);
  return createNativeProcessingClient({
    worker: fake.worker,
    projects: { findById: (id) => (id === 7 ? { id, project_dir: '7-p', status: 'active', archived_at: null } : undefined) },
    projectOperationCoordinator: coordinator,
    ownershipVerifier: { verifyProject: owned },
    registration,
    applicationLogger: { info: log, warn: log, error: log },
    pollMs: 1,
  });
}

const submission = (overrides = {}) => ({
  projectId: 7, operation: 'watermark', assetCount: 2, kind: 'watermark',
  plan: () => ({ specification: SPEC, paths: 2 }), present: (result) => ({ result }), ...overrides,
});

// A keyed disabled creation's authority, resolved from the
// request's own evidence, is bound to the specification's authorizing page
// only.
describe('keyed category creation authority', () => {
  const creation = {
    ticket: 'original-ticket', operationType: 'projects.asset-category.disabled.create',
    targetScope: 'project:7:asset-categories', displayName: 'Sketches', directorySlug: 'sketches',
  };

  it('carries the exact creation on the authorizing job_proceed page and on nothing else', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const authorized = [];
    const authorize = async (action, _target, send, bound) => {
      authorized.push([action, bound ?? null]);
      return send({ authority: 'A', authority_owner: 'O' });
    };
    // Long enough to be delivered in several pages.
    const specification = { project: 7, operation: 'create_disabled', padding: 'x'.repeat(150_000) };
    const pending = runWithRequestAuthority(authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification, creation }));
    await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    fake.finish(1, 'succeeded', { category_catalogue: { keyed: { disposition: 'committed' } } });
    expect(await pending).toEqual({ keyed: { disposition: 'committed' } });
    expect(fake.jobs.get(1).received).toBe(JSON.stringify(specification));
    const pages = fake.sent.filter(({ type }) => type === 'job_proceed');
    expect(pages.length).toBeGreaterThan(1);
    const protectedRequests = authorized.filter(([action]) => action === 'job_submit' || action === 'job_proceed');
    expect(protectedRequests).toEqual([['job_submit', null], ['job_proceed', creation]]);
  });

  it('names a creation authority for a keyed disabled creation only, and requires one there', async () => {
    const client = processing(fakeWorker(), { coordinator: createProjectOperationCoordinator() });
    await expect(client.manageCategoryCatalogue({ projectId: 7, specification: { project: 7, operation: 'rename' }, creation }))
      .rejects.toBeInstanceOf(TypeError);
    await expect(client.manageCategoryCatalogue({ projectId: 7, specification: { project: 7, operation: 'create_disabled' } }))
      .rejects.toBeInstanceOf(TypeError);
  });

  // A session without delivery ownership (no correlated exchanges) has no
  // abandonment: as when a deletion races its own session's logout there, a
  // revoked authorizing page sent nothing, so the job never runs. Its stop
  // needs the same revoked authority; with no other way to end it, the
  // session's governed retirement does, and the job is reported as not
  // executed (never as an unknown outcome).
  it('without delivery ownership, a revoked request\'s job is refused at its page and ended by governed retirement', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    let revoked = false;
    const authorize = async (action, _target, send) => {
      if (revoked && (action === 'job_proceed' || action === 'job_cancel')) {
        throw new WorkerErrorResponse({ code: 'authority_stale', message: 'revoked', id: null });
      }
      return send({ authority: 'A', authority_owner: 'O' });
    };
    const specification = { project: 7, operation: 'rename', category_id: 3, display_name: 'X' };
    const pending = runWithRequestAuthority(authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification }));
    await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
    revoked = true;
    fake.select(1);
    await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('close'));
    fake.exit();
    await expect(pending).rejects.toMatchObject({ code: 'not_executed' });
    expect(fake.sent.filter(({ type, proceed }) => type === 'job_proceed' && proceed === true)).toEqual([]);
    expect(fake.sent.map(({ type }) => type)).not.toContain('job_cancel');
  });

  it('a page denied while the stop is still admitted cancels the job and settles it as not executed', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const authorize = async (action, _target, send) => {
      if (action === 'job_proceed') throw new WorkerErrorResponse({ code: 'csrf_invalid', message: 'denied', id: null });
      return send({ authority: 'A', authority_owner: 'O' });
    };
    const pending = runWithRequestAuthority(authorize, () => client.manageCategoryCatalogue({
      projectId: 7, specification: { project: 7, operation: 'rename', category_id: 3, display_name: 'X' },
    }));
    await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
    fake.select(1);
    await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('job_cancel'));
    fake.settle(1);
    await expect(pending).rejects.toMatchObject({ code: 'not_executed' });
    expect(fake.sent.map(({ type }) => type)).not.toContain('close');
  });

  // NAA-RQ1-D05: the delivery owner abandons its own unaccepted job, so a
  // revoked session neither retires the deployment nor leaves the grant held.
  describe('owner abandonment of an unauthorized job (correlated session)', () => {
    const rename = { project: 7, operation: 'rename', category_id: 3, display_name: 'X' };
    const revocable = () => {
      const state = { revoked: false, actions: [] };
      state.authorize = async (action, _target, send) => {
        state.actions.push(action);
        if (state.revoked && action !== 'job_submit') {
          throw new WorkerErrorResponse({ code: 'authority_stale', message: 'revoked', id: null });
        }
        return send({ authority: 'A', authority_owner: 'O' });
      };
      return state;
    };

    it('abandons a job whose authorizing page was denied before sending, and the same grant then progresses', async () => {
      const fake = fakeWorker({ owners: true });
      const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
      const authority = revocable();
      const pending = runWithRequestAuthority(authority.authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification: rename }));
      await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
      authority.revoked = true;
      fake.select(1);
      await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('job_abandon'));
      expect(fake.sent.find(({ type }) => type === 'job_abandon')).toEqual({ type: 'job_abandon', job_id: 1, owner: '901' });
      fake.settle(1);
      await expect(pending).rejects.toMatchObject({ code: 'not_executed', cause: { code: 'authority_stale' } });
      const types = fake.sent.map(({ type }) => type);
      expect(types).not.toContain('close');
      expect(types).not.toContain('job_cancel');
      expect(fake.sent.filter(({ type, proceed }) => type === 'job_proceed' && proceed === true)).toEqual([]);
      expect(authority.actions).not.toContain('job_abandon');
      expect(types.at(-1)).toBe('job_release');

      // A valid later request on the same grant completes without restart.
      authority.revoked = false;
      const next = runWithRequestAuthority(authority.authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification: rename }));
      await vi.waitFor(() => expect(fake.jobs.get(2)?.state).toBe('queued'));
      fake.select(2);
      await vi.waitFor(() => expect(fake.jobs.get(2).gate.state).toBe('authorized'));
      fake.finish(2, 'succeeded', { category_catalogue: { renamed: true } });
      expect(await next).toEqual({ renamed: true });
      expect(fake.sent.map(({ type }) => type)).not.toContain('close');
    });

    it('abandons a job whose authorizing page the worker refused, without retirement', async () => {
      const fake = fakeWorker({ owners: true });
      const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
      const authority = revocable();
      fake.worker.refusePage = 'authority_stale';
      const pending = runWithRequestAuthority(authority.authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification: rename }));
      await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
      fake.select(1);
      await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('job_abandon'));
      fake.settle(1);
      await expect(pending).rejects.toMatchObject({ code: 'not_executed', cause: { code: 'authority_stale' } });
      expect(fake.sent.map(({ type }) => type)).not.toContain('close');
    });

    it('follows execution the worker accepted after all, and never stops it', async () => {
      const fake = fakeWorker({ owners: true });
      const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
      const authority = revocable();
      fake.worker.refusePage = 'authority_stale';
      const relay = fake.worker.answer;
      // The stand-in's page refusal stands in for one whose acceptance the
      // worker decided first: its gate reads authorized when abandoned.
      fake.worker.answer = (type, fields, owner) => {
        if (type === 'job_abandon') fake.jobs.get(fields.job_id).gate = { state: 'authorized' };
        return relay(type, fields, owner);
      };
      const pending = runWithRequestAuthority(authority.authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification: rename }));
      await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
      fake.select(1);
      await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('job_abandon'));
      expect(fake.jobs.get(1).stop).toBe(false);
      fake.finish(1, 'succeeded', { category_catalogue: { renamed: true } });
      expect(await pending).toEqual({ renamed: true });
      const types = fake.sent.map(({ type }) => type);
      expect(types).not.toContain('job_cancel');
      expect(types).not.toContain('close');
    });

    it('keeps governed retirement for an abandonment whose reply is lost', async () => {
      const fake = fakeWorker({ owners: true });
      const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
      const authority = revocable();
      fake.worker.failOn = new Set(['job_abandon']);
      const pending = runWithRequestAuthority(authority.authorize, () => client.manageCategoryCatalogue({ projectId: 7, specification: rename }));
      await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
      authority.revoked = true;
      fake.select(1);
      await vi.waitFor(() => expect(fake.sent.map(({ type }) => type)).toContain('close'));
      fake.exit();
      await expect(pending).rejects.toMatchObject({ code: 'not_executed' });
    });
  });

  it('refuses to carry a creation on any request but an authorizing page', async () => {
    const fake = fakeWorker();
    const channel = nativeJobChannel(fake.worker);
    const authorize = async (_action, _target, send) => send({ authority: 'A', authority_owner: 'O' });
    await expect(runWithRequestAuthority(authorize, () => channel.request('job_cancel', { job_id: 1 }, undefined, { creation })))
      .rejects.toBeInstanceOf(TypeError);
    expect(fake.sent).toEqual([]);
  });
});

describe('native processing client', () => {
  it('holds no coordination while queued, then validates, plans from the current state, declares and authorizes once selected', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const held = observed(fake, coordinator);
    const events = [];
    const steps = [];
    // The application's state when the job was submitted; it changes while the job waits.
    let current = { specification: SPEC, paths: 2 };
    const client = processing(fake, {
      coordinator, events, owned: () => steps.push(['verify', coordinator.isActive(7)]),
    });
    const id = await client.submit(submission({
      plan: () => { steps.push(['plan', coordinator.isActive(7)]); return current; },
    }));
    // Submission names the job alone; nothing of its specification.
    expect(fake.sent[0]).toEqual({ type: 'job_submit', submission: 1, job: { kind: 'watermark', project: '7' } });
    // Large enough for several pages, with text JSON must escape.
    const spec = JSON.stringify({ items: Array.from({ length: 12000 }, (_, i) => `asset "${i}" \\ é😀`) });
    current = { specification: spec, paths: 12000 };

    // Queued: polled without coordination, nothing validated.
    await vi.waitFor(() => expect(held.filter(([type]) => type === 'job_query').length).toBeGreaterThan(3));
    expect(coordinator.isActive(7)).toBe(false);
    expect(held.every(([, active]) => !active)).toBe(true);
    expect(steps).toEqual([]);
    expect(await client.getJob(id)).toEqual({
      id, projectId: 7, state: 'queued', progress: null, result: null, error: null, report: null, presentation: 'result',
    });
    expect(client.hasActiveJobs()).toBe(true);

    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    expect(steps).toEqual([['verify', true], ['plan', true]]);
    const pages = fake.sent.filter((request) => request.type === 'job_proceed');
    expect(pages.length).toBeGreaterThan(2);
    // The changed plan is delivered whole, declared once by its first page.
    expect(pages.map((page) => page.data ?? '').join('')).toBe(spec);
    expect(fake.jobs.get(1)).toMatchObject({ received: spec, declared: { bytes: Buffer.byteLength(spec), paths: 12000 } });
    expect(pages[0]).toMatchObject({ offset: 0, specification: { bytes: Buffer.byteLength(spec), paths: 12000 } });
    expect(pages.slice(1).some((page) => 'specification' in page)).toBe(false);
    expect(pages.filter((page) => page.proceed)).toEqual([pages.at(-1)]);
    for (const { type, ...fields } of pages) {
      expect(fields.token).toBe(token(1));
      expect(() => encodeFrame(jobRequestMessage(2 ** 53 - 1, type, fields))).not.toThrow();
    }
    expect(held.filter(([type]) => type === 'job_proceed').every(([, active]) => active)).toBe(true);

    // Held while it runs, and released only after its terminal state and the release of its result.
    expect(await client.getJob(id)).toMatchObject({ state: 'running' });
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(coordinator.isActive(7)).toBe(true);
    fake.finish(1, 'succeeded', { status: 'done', convertedCount: 2 });
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(held.at(-1)).toEqual(['job_release', true]);
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    expect(await client.getJob(id)).toEqual({
      id, projectId: 7, state: 'succeeded', progress: null, result: { result: { status: 'done', convertedCount: 2 } }, error: null, report: null,
      presentation: 'result',
    });
    // One lifecycle event per transition, however often the same state was polled.
    expect(events).toEqual(['processing.job.queued', 'processing.job.started', 'processing.job.succeeded']);
  });

  // EA-02-WP2: the permanent selected delivery that takes no project
  // coordination (the one a phased native job's composition uses; today the
  // category deletion's) validates, plans, declares and authorizes while
  // another caller holds the project's coordination, never entering it.
  it('serves an uncoordinated selected delivery while the project coordination is held elsewhere, never taking it', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    let unblock;
    const blocker = coordinator.runAsync(7, () => new Promise((resolve) => { unblock = resolve; }));
    const entered = [];
    const runAsync = coordinator.runAsync;
    coordinator.runAsync = (projectId, callback) => { entered.push(projectId); return runAsync(projectId, callback); };
    const client = processing(fake, { coordinator });
    const deletion = client.deleteCategory({ projectId: 7, categoryId: 3, slug: 'art' });
    await vi.waitFor(() => expect(fake.jobs.get(1)?.state).toBe('queued'));
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    expect(fake.jobs.get(1).received).toBe(JSON.stringify({
      scope: { project_id: 7, directory: '7-p', archived: false }, category: { id: 3, slug: 'art' },
    }));
    expect(coordinator.isActive(7)).toBe(true);
    expect(entered).toEqual([]);
    fake.finish(1, 'succeeded', { category_deletion: { deleted: true } });
    expect(await deletion).toEqual({ deleted: true });
    expect(entered).toEqual([]);
    unblock();
    await blocker;
  });

  it('presents the retained result of a native job that failed or was stopped after it began', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const cases = [
      ['failed', { archives: ['published', 'uncertain'] }, { result: { archives: ['published', 'uncertain'] } }],
      ['cancelled', { archives: ['published', 'stopped'] }, { result: { archives: ['published', 'stopped'] } }],
      ['cancelled', undefined, null],
    ];
    for (const [index, [state, retained, result]] of cases.entries()) {
      const id = await client.submit(submission());
      fake.select(index + 1);
      await vi.waitFor(() => expect(fake.jobs.get(index + 1).gate.state).toBe('authorized'));
      fake.finish(index + 1, state, retained);
      await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
      expect(await client.getJob(id)).toMatchObject({ state, result });
    }
  });

  it('never proceeds a job cancelled while it waits for coordination, and refuses cancellation once authorized', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    let unblock;
    const blocker = coordinator.runAsync(7, () => new Promise((resolve) => { unblock = resolve; }));
    const entered = [];
    const runAsync = coordinator.runAsync;
    coordinator.runAsync = (projectId, callback) => { entered.push(projectId); return runAsync(projectId, callback); };
    const events = [];
    const client = processing(fake, {
      coordinator, events, owned: () => { throw new Error('never validated'); },
    });
    const id = await client.submit(submission({ plan: () => { throw new Error('never planned'); } }));
    fake.select(1);
    await vi.waitFor(() => expect(entered).toEqual([7]));
    // Selected, but still waiting for the project's coordination.
    expect(await client.getJob(id)).toMatchObject({ state: 'queued' });
    expect(await client.cancel(id)).toBe(true);
    // Stopped, but queued until the worker reports it settled.
    expect(await client.getJob(id)).toMatchObject({ state: 'queued', error: null });
    fake.settle(1);
    expect(await client.getJob(id)).toMatchObject({ state: 'cancelled' });
    expect(await client.cancel(id)).toBe(false);
    unblock();
    await blocker;
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(fake.sent.some((request) => request.type === 'job_proceed')).toBe(false);
    expect(events).toEqual(['processing.job.queued', 'processing.job.cancelled']);

    // Once authorized, a cancellation is refused without stopping the job.
    const running = fakeWorker();
    const runningEvents = [];
    const second = processing(running, { coordinator: createProjectOperationCoordinator(), events: runningEvents });
    const runningId = await second.submit(submission());
    running.select(1);
    await vi.waitFor(() => expect(running.jobs.get(1).gate.state).toBe('authorized'));
    expect(await second.cancel(runningId)).toBe(false);
    expect(await second.cancel(runningId)).toBe(false);
    expect(running.sent.some((request) => request.type === 'job_cancel')).toBe(false);
    expect(runningEvents.filter((event) => event === 'processing.job.cancel_rejected')).toHaveLength(1);
    running.finish(1, 'succeeded');
    await vi.waitFor(() => expect(second.hasActiveJobs()).toBe(false));
  });

  it('never declares or delivers a specification planned after a cancellation, nor one the worker refuses', async () => {
    const fake = fakeWorker({ specificationBytes: SPEC.length - 1 });
    const coordinator = createProjectOperationCoordinator();
    const events = [];
    const client = processing(fake, { coordinator, events });
    let finishPlan;
    const id = await client.submit(submission({ plan: () => new Promise((resolve) => { finishPlan = resolve; }) }));
    fake.select(1);
    await vi.waitFor(() => expect(finishPlan).toBeTypeOf('function'));
    expect(await client.cancel(id)).toBe(true);
    finishPlan({ specification: SPEC, paths: 2 });
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(await client.getJob(id)).toMatchObject({ state: 'queued' });
    fake.settle(1);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(fake.sent.some((request) => request.type === 'job_proceed')).toBe(false);
    expect(await client.getJob(id)).toMatchObject({ state: 'cancelled', error: null });
    expect(events).toEqual(['processing.job.queued', 'processing.job.cancelled']);

    // The worker refuses a declaration beyond its limits: nothing more is
    // delivered, and the job fails only once the worker reports it settled.
    events.length = 0;
    const refused = await client.submit(submission());
    fake.select(2);
    await vi.waitFor(() => expect(fake.jobs.get(2).stop).toBe(true));
    const pages = fake.sent.filter((request) => request.type === 'job_proceed' && request.job_id === 2);
    expect(pages).toEqual([{
      type: 'job_proceed', job_id: 2, token: token(2), offset: 0,
      specification: { bytes: Buffer.byteLength(SPEC), paths: 2 }, data: SPEC, proceed: true,
    }]);
    expect(await client.getJob(refused)).toMatchObject({ state: 'queued', error: null });
    expect(await client.cancel(refused)).toBe(false);
    fake.settle(2);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(await client.getJob(refused)).toMatchObject({ state: 'failed', error: { code: 'PROCESSING_FAILED' } });
    expect(events).toEqual(['processing.job.queued', 'processing.job.failed']);
  });

  it('runs a legacy body only once the worker reports it executing, inside the coordination, until its reported outcome settles', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const held = observed(fake, coordinator);
    const events = [];
    const client = processing(fake, { coordinator, events });
    const runs = [];
    let finishBody;
    const execute = vi.fn(({ jobId, updateProgress }) => {
      runs.push({ jobId, held: coordinator.isActive(7) });
      updateProgress({ completed: 1, total: 2 });
      return new Promise((resolve) => { finishBody = resolve; });
    });
    const validate = vi.fn(() => { if (!coordinator.isActive(7)) throw new Error('validated without coordination'); });
    const id = await client.submitLegacyBody({ projectId: 7, operation: 'convert', assetCount: 2, execute, validate });
    expect(fake.sent[0]).toEqual({ type: 'job_submit', submission: 1, job: { kind: 'legacy_convert', project: '7' } });

    // Queued: polled without coordination; nothing validated or run.
    await vi.waitFor(() => expect(held.filter(([type]) => type === 'job_query').length).toBeGreaterThan(3));
    expect(held.every(([, active]) => !active)).toBe(true);
    expect(validate).not.toHaveBeenCalled();

    // Selected: validated and authorized with no specification, yet the body
    // waits until the worker reports it executing; cancellation is refused.
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    expect(validate).toHaveBeenCalledTimes(1);
    expect(fake.sent.filter((request) => request.type === 'job_proceed')).toEqual([
      { type: 'job_proceed', job_id: 1, token: token(1), offset: 0, proceed: true },
    ]);
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(execute).not.toHaveBeenCalled();
    expect(await client.cancel(id)).toBe(false);

    fake.execute(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).progress).toEqual({ completed: 1, total: 2 }));
    expect(runs).toEqual([{ jobId: id, held: true }]);
    expect(await client.getJob(id)).toMatchObject({ state: 'running', progress: { completed: 1, total: 2 } });

    // Its own outcome is reported; the coordination is kept until the worker settles the job.
    const result = { result: { convertedCount: 2 }, refreshUrl: '/projects/7/assets' };
    finishBody(result);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate).toEqual({ state: 'reported' }));
    expect(fake.sent.filter((request) => request.type === 'job_report').at(-1)).toEqual({
      type: 'job_report', job_id: 1, token: token(1), outcome: 'succeeded',
    });
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(coordinator.isActive(7)).toBe(true);
    fake.finish(1, 'succeeded');
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    expect(held.filter(([type]) => type === 'job_report').every(([, active]) => active)).toBe(true);
    expect(await client.getJob(id)).toEqual({
      id, projectId: 7, state: 'succeeded', progress: { completed: 1, total: 2 }, result, error: null, report: null,
      presentation: 'result',
    });
    expect(events).toEqual([
      'processing.job.queued', 'processing.job.cancel_rejected', 'processing.job.started', 'processing.job.succeeded',
    ]);
  });

  it('keeps the coordination until a legacy body finishes when the worker exits under it, taking no outcome from the exit', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const client = processing(fake, { coordinator });
    // A failed body is presented as the existing processing queue presents it.
    const failed = await client.submitLegacyBody({
      projectId: 7,
      operation: 'workflow-prompt',
      execute: () => { throw Object.assign(new Error('rollback unresolved'), { code: 'RECOVERY_REQUIRED' }); },
    });
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    fake.execute(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).outcome).toBe('failed'));
    fake.finish(1, 'failed');
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(await client.getJob(failed)).toMatchObject({ state: 'failed', error: PROCESSING_RECOVERY_REQUIRED_FAILURE });

    let finishBody;
    const id = await client.submitLegacyBody({
      projectId: 7,
      operation: 'convert',
      // Progress keeps arriving after the first report has failed.
      execute: ({ updateProgress }) => new Promise((resolve) => {
        finishBody = async () => {
          updateProgress({ completed: 1, total: 2 });
          await new Promise((wait) => { setTimeout(wait, 5); });
          updateProgress({ completed: 2, total: 2 });
          resolve({});
        };
      }),
    });
    fake.select(2);
    await vi.waitFor(() => expect(fake.jobs.get(2).gate.state).toBe('authorized'));
    fake.execute(2);
    await vi.waitFor(() => expect(finishBody).toBeTypeOf('function'));
    // The worker exits while the body runs: no new operation is admitted,
    // and the body keeps the project's coordination until it has finished.
    fake.worker.failure = Object.assign(new Error('worker exited'), { code: 'not_connected' });
    fake.worker.state = 'failed';
    fake.exit();
    await expect(client.submitLegacyBody({ projectId: 7, operation: 'convert', execute: () => {} }))
      .rejects.toMatchObject({ code: 'native_unavailable' });
    await new Promise((resolve) => { setTimeout(resolve, 20); });
    expect(coordinator.isActive(7)).toBe(true);
    expect(client.hasActiveJobs()).toBe(true);
    finishBody();
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    expect(fake.sent.at(-1)).toEqual({ type: 'close' });
    expect(fake.sent.some((request) => request.type === 'job_report' && request.job_id === 2 && request.outcome))
      .toBe(false);
    expect(client.hasActiveJobs()).toBe(false);
    await expect(client.getJob(id)).rejects.toMatchObject({ code: 'native_unavailable' });
  });

  it('leaves admission to the worker, whose refusal for capacity is answered as busy after a bounded wait', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    // More outstanding reservations than the worker queues and runs at once.
    const reservations = Array.from({ length: 150 }, () => client.reserveSubmission(7));
    expect(client.hasActiveJobs()).toBe(true);
    for (const reservation of reservations) reservation.release();
    expect(client.hasActiveJobs()).toBe(false);
    fake.worker.refuseSubmit = 'capacity_reached';
    await expect(client.submit(submission())).rejects.toMatchObject({ name: 'NativeProcessingError', code: 'native_busy' });
    expect(fake.sent.filter((request) => request.type === 'job_submit').length).toBeGreaterThan(1);
    expect(client.hasActiveJobs()).toBe(false);
    // Nothing was admitted, so the session is kept and the next submission is taken.
    fake.worker.refuseSubmit = null;
    expect(await client.submit(submission())).toEqual(expect.any(String));
    expect(fake.sent.some((request) => request.type === 'close')).toBe(false);
  });

  it('answers a status request it cannot queue as busy, and shares one still waiting for the same job', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const id = await client.submit(submission());
    const queries = deferred(fake, 'job_query');
    // The delivery's own poll holds the exchange; status requests wait behind it.
    await vi.waitFor(() => expect(queries).toHaveLength(1));
    const asked = fake.sent.length;
    const statuses = [client.getJob(id), client.getJob(id), client.getJob(id)];
    queries.shift()();
    await vi.waitFor(() => expect(queries.length).toBeGreaterThan(0));
    while (queries.length > 0) queries.shift()();
    for (const status of await Promise.all(statuses)) expect(status).toMatchObject({ id, state: 'queued' });
    // One query answered all three.
    expect(fake.sent.slice(asked).filter((request) => request.type === 'job_query').length).toBeLessThanOrEqual(2);
  });

  it('keeps coordination until the worker exit is confirmed and its own Node.js work has finished', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    let finishPlan;
    const client = processing(fake, { coordinator });
    const id = await client.submit(submission({ plan: () => new Promise((resolve) => { finishPlan = resolve; }) }));
    fake.select(1);
    await vi.waitFor(() => expect(finishPlan).toBeTypeOf('function'));
    // The worker exits while the planning seam still runs inside the coordination.
    fake.worker.failure = Object.assign(new Error('worker exited'), { code: 'not_connected' });
    fake.worker.state = 'failed';
    fake.exit();
    await new Promise((resolve) => { setTimeout(resolve, 20); });
    expect(coordinator.isActive(7)).toBe(true);
    expect(client.hasActiveJobs()).toBe(true);
    finishPlan({ specification: SPEC, paths: 2 });
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    expect(fake.sent.at(-1)).toEqual({ type: 'close' });
    // Nothing planned after the worker failed was declared or authorized.
    expect(fake.jobs.get(1).gate).toEqual({ state: 'waiting', token: token(1), received: 0 });
    expect(client.hasActiveJobs()).toBe(false);
    await expect(client.getJob(id)).rejects.toMatchObject({ code: 'native_unavailable' });
    await expect(client.submit(submission())).rejects.toMatchObject({ code: 'native_unavailable' });
  });

  it('services registration in the coordination it holds, without acquiring it again, through a connected shutdown', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const entered = [];
    const runAsync = coordinator.runAsync;
    coordinator.runAsync = (projectId, callback) => { entered.push(projectId); return runAsync(projectId, callback); };
    const attempts = [];
    const registration = (gate) => {
      attempts.push({ gate, held: coordinator.isActive(7) });
      return 'committed';
    };
    const client = processing(fake, { coordinator, registration });
    await client.submit(submission());
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    // Another job of the project queues behind the one holding its coordination.
    expect(coordinator.isActive(7)).toBe(true);
    const queuedId = await client.submit(submission());
    expect(await client.getJob(queuedId)).toMatchObject({ state: 'queued' });

    const shutdown = client.shutdown();
    await vi.waitFor(() => expect(fake.sent.some((request) => request.type === 'engine_shutdown')).toBe(true));
    await expect(client.submit(submission())).rejects.toMatchObject({ code: 'native_unavailable' });
    // The queued job is cancelled; the running one presents a round after the stop.
    await vi.waitFor(async () => expect(await client.getJob(queuedId)).toMatchObject({ state: 'cancelled' }));
    const round = { operation_id: OP, generation: GENERATION, round: 1, permit_token: PERMIT };
    fake.present(1, round);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('attempted'));
    expect(attempts).toEqual([{ gate: { state: 'registration', token: token(1), ...round }, held: true }]);
    const report = fake.sent.findIndex((request) => request.type === 'job_registration');
    expect(fake.sent[report]).toEqual({
      type: 'job_registration', job_id: 1, token: token(1), operation_id: OP, round: 1, attempt: 'committed',
    });
    expect(report).toBeGreaterThan(fake.sent.findIndex((request) => request.type === 'engine_shutdown'));
    expect(entered).toEqual([7]);
    // Still connected while the job runs.
    expect(fake.sent.some((request) => request.type === 'close')).toBe(false);
    expect(coordinator.isActive(7)).toBe(true);

    fake.finish(1, 'cancelled');
    fake.exit();
    await expect(shutdown).resolves.toMatchObject({
      complete: true, exit: { code: 0, signal: null }, unconfirmed: false, outstanding: { deliveries: 0, jobs: [] },
    });
    // The worker was given the shutdown's budget, less what this side keeps to end it.
    const budget = fake.sent.find((request) => request.type === 'engine_shutdown').budget_ms;
    expect(budget).toBeGreaterThan(8000);
    expect(budget).toBeLessThanOrEqual(8500);
    expect(fake.sent.at(-1)).toEqual({ type: 'close' });
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
  });

  it('decides a cancellation made while the authorizing page is in flight by the worker\'s answer to that page', async () => {
    // The worker refuses the page: the job was never authorized, so the cancellation stops it.
    const fake = fakeWorker({ specificationBytes: SPEC.length - 1 });
    const pages = deferred(fake, 'job_proceed');
    const events = [];
    const client = processing(fake, { coordinator: createProjectOperationCoordinator(), events });
    const id = await client.submit(submission());
    fake.select(1);
    await vi.waitFor(() => expect(pages).toHaveLength(1));
    const cancelling = client.cancel(id);
    pages.shift()();
    expect(await cancelling).toBe(true);
    expect(fake.jobs.get(1).stop).toBe(true);
    fake.settle(1);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(await client.getJob(id)).toMatchObject({ state: 'cancelled', error: null });
    expect(events).toEqual(['processing.job.queued', 'processing.job.cancelled']);

    // The worker accepts it: the cancellation is refused and no stop is sent.
    const accepted = fakeWorker();
    const acceptedPages = deferred(accepted, 'job_proceed');
    const second = processing(accepted, { coordinator: createProjectOperationCoordinator() });
    const runningId = await second.submit(submission());
    accepted.select(1);
    await vi.waitFor(() => expect(acceptedPages).toHaveLength(1));
    const refused = second.cancel(runningId);
    acceptedPages.shift()();
    expect(await refused).toBe(false);
    expect(accepted.sent.some((request) => request.type === 'job_cancel')).toBe(false);
    expect(accepted.jobs.get(1)).toMatchObject({ stop: false, gate: { state: 'authorized' } });
    accepted.finish(1, 'succeeded');
    await vi.waitFor(() => expect(second.hasActiveJobs()).toBe(false));
    expect(await second.getJob(runningId)).toMatchObject({ state: 'succeeded' });
  });

  it('keeps a cancellation the worker accepted when planning fails after it', async () => {
    const fake = fakeWorker();
    const events = [];
    const client = processing(fake, { coordinator: createProjectOperationCoordinator(), events });
    let rejectPlan;
    const id = await client.submit(submission({ plan: () => new Promise((_, reject) => { rejectPlan = reject; }) }));
    fake.select(1);
    await vi.waitFor(() => expect(rejectPlan).toBeTypeOf('function'));
    expect(await client.cancel(id)).toBe(true);
    rejectPlan(new Error('the project changed'));
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    // Still stopping: nothing is reported before the worker settles it.
    expect(await client.getJob(id)).toMatchObject({ state: 'queued', error: null });
    fake.settle(1);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(await client.getJob(id)).toMatchObject({ state: 'cancelled', error: null });
    expect(events).toEqual(['processing.job.queued', 'processing.job.cancelled']);
  });

  it('keeps serving other deliveries when the worker prunes a settled record before it is observed', async () => {
    const fake = fakeWorker();
    const rounds = [];
    const client = processing(fake, {
      coordinator: createProjectOperationCoordinator(),
      registration: (gate) => { rounds.push(gate.round); return 'committed'; },
    });
    const serving = await client.submit(submission());
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    // A queued job's record is pruned while the running job presents a registration round.
    const pruned = await client.submit(submission());
    await vi.waitFor(() => expect(fake.sent.some((request) => request.type === 'job_query' && request.job_id === 2)).toBe(true));
    fake.prune(2);
    fake.present(1, { operation_id: OP, generation: GENERATION, round: 1, permit_token: PERMIT });
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('attempted'));
    expect(rounds).toEqual([1]);
    expect(await client.getJob(pruned)).toBeNull();

    // An authorized job whose record is pruned before its settlement is seen:
    // its outcome is not invented, and the session is not ended.
    fake.finish(1, 'succeeded', { status: 'done' });
    fake.prune(1);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(await client.getJob(serving)).toBeNull();
    expect(fake.sent.some((request) => request.type === 'close')).toBe(false);
    const next = await client.submit(submission());
    expect(fake.sent.filter((request) => request.type === 'job_submit')).toHaveLength(3);
    expect(await client.cancel(next)).toBe(true);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
  });

  it('answers a cancellation that races the expiry of a settled record as stopping nothing, keeping the session', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const id = await client.submit(submission());
    const stops = deferred(fake, 'job_cancel');
    const cancelling = client.cancel(id);
    await vi.waitFor(() => expect(stops).toHaveLength(1));
    // Settled and pruned before the worker reads the stop.
    fake.finish(1, 'failed');
    fake.prune(1);
    stops.shift()();
    expect(await cancelling).toBe(false);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(fake.sent.some((request) => request.type === 'close')).toBe(false);

    const next = await client.submit(submission());
    const stopping = client.cancel(next);
    await vi.waitFor(() => expect(stops).toHaveLength(1));
    stops.shift()();
    expect(await stopping).toBe(true);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
  });

  it('ends the session when the worker denies a job it admitted, keeping coordination until its exit is confirmed', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const client = processing(fake, { coordinator });
    const id = await client.submit(submission());
    fake.select(1);
    await vi.waitFor(() => expect(fake.jobs.get(1).gate.state).toBe('authorized'));
    fake.deny(1);
    await vi.waitFor(() => expect(fake.sent.at(-1)).toEqual({ type: 'close' }));
    await new Promise((resolve) => { setTimeout(resolve, 20); });
    expect(coordinator.isActive(7)).toBe(true);
    expect(client.hasActiveJobs()).toBe(true);
    fake.exit();
    await vi.waitFor(() => expect(coordinator.isActive(7)).toBe(false));
    expect(client.hasActiveJobs()).toBe(false);
    await expect(client.getJob(id)).rejects.toMatchObject({ code: 'native_unavailable' });

    // A read of a finished job the worker denies ends the session as well.
    const read = fakeWorker();
    const reader = processing(read, { coordinator: createProjectOperationCoordinator() });
    const finished = await reader.submit(submission());
    expect(await reader.cancel(finished)).toBe(true);
    await vi.waitFor(() => expect(reader.hasActiveJobs()).toBe(false));
    read.deny(1);
    await expect(reader.getJob(finished)).rejects.toMatchObject({ code: 'native_unavailable' });
    expect(read.sent.at(-1)).toEqual({ type: 'close' });
  });

  it('fails only a submission the supervisor refused unsent, without ending the session', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const ticket = client.reserveSubmission(7);
    await expect(client.submit(submission({ fields: { note: 'x'.repeat(70 * 1024) }, reservation: ticket })))
      .rejects.toMatchObject({ code: 'invalid_request', cause: { name: 'NativeWorkerError' } });
    expect(fake.sent).toEqual([]);
    expect(client.hasActiveJobs()).toBe(false);
    const id = await client.submit(submission());
    expect(fake.sent[0]).toMatchObject({ type: 'job_submit', submission: 2 });
    expect(await client.cancel(id)).toBe(true);
    await vi.waitFor(() => expect(client.hasActiveJobs()).toBe(false));
    expect(fake.sent.some((request) => request.type === 'close')).toBe(false);
  });

  it('refuses a legacy-body kind through generic submit before sending it, leaving the reservation with its holder', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const ticket = client.reserveSubmission(7);
    for (const kind of ['legacy_convert', 'legacy_workflow_prompt']) {
      await expect(client.submit(submission({ kind }))).rejects.toThrow(TypeError);
      await expect(client.submit(submission({ kind, reservation: ticket }))).rejects.toThrow(TypeError);
    }
    expect(fake.sent).toEqual([]);
    expect(client.hasActiveJobs()).toBe(true);
    expect(ticket.release()).toBe(true);
    expect(client.hasActiveJobs()).toBe(false);
  });

  it('lets a submission reservation authorize one submission at most, and only while it is held', async () => {
    const fake = fakeWorker();
    const client = processing(fake, { coordinator: createProjectOperationCoordinator() });
    const released = client.reserveSubmission(7);
    expect(released.release()).toBe(true);
    expect(released.release()).toBe(false);
    await expect(client.submit(submission({ reservation: released }))).rejects.toThrow(TypeError);
    expect(client.hasActiveJobs()).toBe(false);

    const ticket = client.reserveSubmission(7);
    const id = await client.submit(submission({ reservation: ticket }));
    await expect(client.submit(submission({ reservation: ticket }))).rejects.toThrow(TypeError);
    // Its holder no longer releases what the submission now accounts for.
    expect(ticket.release()).toBe(false);
    let idle = false;
    client.waitForIdle().then(() => { idle = true; });
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(client.hasActiveJobs()).toBe(true);
    expect(idle).toBe(false);
    expect(await client.cancel(id)).toBe(true);
    await vi.waitFor(() => expect(idle).toBe(true));
    expect(fake.sent.filter((request) => request.type === 'job_submit')).toHaveLength(1);

    // A refused submission releases its own reservation once, and no other.
    fake.worker.refuseSubmit = 'malformed_message';
    const refused = client.reserveSubmission(7);
    const other = client.reserveSubmission(7);
    await expect(client.submit(submission({ reservation: refused }))).rejects.toMatchObject({ code: 'malformed_message' });
    expect(refused.release()).toBe(false);
    expect(client.hasActiveJobs()).toBe(true);
    expect(other.release()).toBe(true);
    expect(client.hasActiveJobs()).toBe(false);
  });

  it('presents a report summary first, reads its detail by page from its own record, and maps every refusal (N1)', async () => {
    const fake = fakeWorker();
    const coordinator = createProjectOperationCoordinator();
    const real = nativeJobChannel(fake.worker);
    let observer = null;
    const answers = [];
    const channel = {
      ...real,
      observeReports(listener) {
        observer = listener;
        return () => {};
      },
      readReport: vi.fn(async () => {
        const answer = answers.shift();
        if (answer instanceof Error) throw answer;
        return answer;
      }),
    };
    const client = createNativeProcessingClient({
      worker: fake.worker,
      projects: { findById: (id) => (id === 7 ? { id, project_dir: '7-p', status: 'active', archived_at: null } : undefined) },
      projectOperationCoordinator: coordinator,
      ownershipVerifier: { verifyProject: () => {} },
      pollMs: 1,
      channel,
    });
    const id = await client.submit(submission());
    const jobId = Number(fake.sent[0].submission);
    expect(await client.getJobReport('unknown', { section: 'sources' })).toBeNull();
    await expect(client.getJobReport(id, { section: 'sources' })).rejects.toMatchObject({ code: 'report_unavailable' });
    expect((await client.getJob(id)).report).toBeNull();
    // Its publication confirmed: the summary is the job's own record from now on.
    const summary = { outputs: 2, identities: { state: 'recorded', count: 2 } };
    const record = Object.freeze({ jobId, result: { session: '5', job: String(jobId) }, summary, expired: false });
    observer(record);
    expect((await client.getJob(id)).report).toEqual({ state: 'published', summary, detail: 'available' });
    const body = Buffer.from('{"section":"sources","items":[]}');
    answers.push({ section: 'sources', total: 0, next: null, summary, body });
    expect(await client.getJobReport(id, { section: 'sources', cursor: { position: 0, offset: 0 } }))
      .toEqual({ section: 'sources', total: 0, next: null, summary, body });
    expect(channel.readReport).toHaveBeenLastCalledWith(jobId, { section: 'sources', cursor: { position: 0, offset: 0 } }, record);
    answers.push(new WorkerErrorResponse({ code: 'report_cursor', message: 'cursor', id: null }));
    await expect(client.getJobReport(id, { section: 'sources' })).rejects.toMatchObject({ code: 'report_cursor' });
    answers.push(new NativeWorkerError('busy', 'every exchange is in use'));
    await expect(client.getJobReport(id, { section: 'sources' })).rejects.toMatchObject({ name: 'NativeProcessingError' });
    // Expired: the summary stays, the detail is refused as expired.
    observer(Object.freeze({ ...record, expired: true }));
    await expect(client.getJobReport(id, { section: 'sources' })).rejects.toMatchObject({ code: 'report_expired' });
    expect((await client.getJob(id)).report).toEqual({ state: 'published', summary, detail: 'expired' });
    expect(channel.readReport).toHaveBeenCalledTimes(3);
  });

  it('fixes each job\'s presentation contract at submission: outgoing by default, report-bearing only without present (EA-10A)', async () => {
    const fake = fakeWorker();
    const client = createNativeProcessingClient({
      worker: fake.worker,
      projects: { findById: (id) => (id === 7 ? { id, project_dir: '7-p', status: 'active', archived_at: null } : undefined) },
      projectOperationCoordinator: createProjectOperationCoordinator(),
      ownershipVerifier: { verifyProject: () => {} },
      pollMs: 1,
    });
    await expect(client.submit(submission({ presentation: 'summary' }))).rejects.toThrow(TypeError);
    await expect(client.submit(submission({ presentation: 'report' }))).rejects.toThrow(TypeError);
    expect(fake.sent).toHaveLength(0);
    const outgoing = await client.submit(submission());
    const reporting = await client.submit(submission({ presentation: 'report', present: null }));
    expect((await client.getJob(outgoing)).presentation).toBe('result');
    // Before any report is published, and whatever becomes of it, the job
    // stays report-bearing.
    expect(await client.getJob(reporting)).toMatchObject({ presentation: 'report', result: null, report: null });
  });
});
