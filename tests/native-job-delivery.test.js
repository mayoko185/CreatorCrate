// The delivery channel over one worker connection, against a stand-in
// connection that records every request with the owner token presented and
// answers through the caller's `consume`, as the supervisor does. Exchange
// classes, credit, ordering and physical writing are the supervisor's
// (tests/native-worker-supervisor-correlated.test.js); here: owner tokens
// presented only for what this channel was issued, CAP-01 (only unsent new
// work and independent status are ever busy), shared status queries counted
// through every caller's consumption, reads, retirement that fences at once
// and waits for no exchange, and retained results acknowledged only after a
// complete consumption and an explicit finish.
import { describe, expect, it } from 'vitest';
import { nativeJobChannel, reportPageOf } from '../src/native/job-delivery.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NativeWorkerError } from '../src/native/worker-supervisor.js';
import { BEGIN, pagePayload, position } from './helpers/result-pages.js';

// A report page's frame payload as the worker writes it: the envelope, then
// `report` last with `items` last in it.
function reportPayload(id, jobId, result, { section, total, next, summary, items }) {
  const head = JSON.stringify({ section, total, next, summary }).slice(0, -1);
  return Buffer.from(`{"type":"report_page","id":${id},"job_id":${jobId},"result":${JSON.stringify(result)},"report":${head},"items":${JSON.stringify(items)}}}`);
}

const PAGE = Object.freeze({ processing_restricted: false, unadopted_legacy: { groups: 0, files: 0, gated: false }, entries: [], next: null });
const SCOPE = { scope: { project_id: 7, directory: '7-p', archived: false } };
const flush = () => new Promise((resolve) => { setImmediate(resolve); });
const unsent = (code) => Object.assign(new NativeWorkerError(code, code), { sent: false });

// A connection answering `answer(type, fields, options, record)`; with
// `deferWrites` a request counts as written only once `write()` is called.
function connection({ answer, session = '42', deferWrites = false } = {}) {
  const sent = [];
  const writes = [];
  let id = 0;
  const worker = {
    state: 'ready',
    jobs: true,
    recovery: true,
    correlated: true,
    session,
    fence() { sent.push({ type: 'fence' }); },
    jobRequest(type, fields, options = {}) {
      // As the supervisor does just before writing new work.
      const refusal = options.beforeWrite?.();
      if (refusal) return Promise.reject(Object.assign(refusal, { sent: false }));
      id += 1;
      const record = { type, fields, owner: options.owner, raw: options.raw === true, id };
      sent.push(record);
      if (deferWrites) writes.push(() => options.onWrite?.());
      else options.onWrite?.();
      const consume = options.consume ?? ((reply) => reply);
      return Promise.resolve().then(() => answer(type, fields, options, record)).then((reply) => consume(reply));
    },
  };
  return { worker, sent, write: () => { for (const done of writes.splice(0)) done(); } };
}

describe('native job channel', () => {
  it('presents the owner token the worker issued with later requests about that job or read, and none for independent status or a bare number', async () => {
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') return { job_id: 1, state: 'queued', owner: '900' };
        if (type === 'recovery_view') return { read_id: 3, state: 'pending', owner: '901' };
        if (type === 'read_query') return { read_id: 3, state: 'completed', result: { type: 'recovery_view', page: PAGE } };
        if (type === 'read_release') return { read_id: 3, state: 'released' };
        if (type === 'job_release') return { job_id: 1, state: 'succeeded', owner: '902' };
        return { job_id: fields.job_id, state: 'running' };
      },
    });
    const channel = nativeJobChannel(worker);
    expect(await channel.admit(7, { kind: 'recovery', project: '7' })).toBe(1);
    await channel.request('job_cancel', { job_id: 1 });
    await channel.request('job_cancel', { job_id: 2 });
    await channel.query(1);
    expect(await channel.read('recovery_view', SCOPE, { pollMs: 0, consume: (result) => result.page })).toEqual(PAGE);
    await channel.request('job_release', { job_id: 1 });
    // The release passed the job's ownership to its result: the job's own
    // transitions no longer present it.
    await channel.request('job_cancel', { job_id: 1 });
    expect(sent.map(({ type, owner }) => [type, owner ?? null])).toEqual([
      ['job_submit', null], ['job_cancel', '900'], ['job_cancel', null], ['job_query', null],
      ['recovery_view', null], ['read_query', '901'], ['read_release', '901'],
      ['job_release', '900'], ['job_cancel', null],
    ]);
    expect(channel.retainedResult(1)).toMatchObject({ jobId: 1, result: { session: '42', job: '1' }, disposition: 'retained' });
    expect(channel.communication()).toMatchObject({ owned: 0, readOwners: 0, retained: 1 });
  });

  it('keeps an independent query and each caller counted until that caller consumed the answer, bounding callers, queries and waves', async () => {
    const answers = [];
    const { worker, sent, write } = connection({
      deferWrites: true,
      answer: (type, fields) => new Promise((resolve) => { answers.push(() => resolve({ job_id: fields.job_id, state: 'running' })); }),
    });
    const channel = nativeJobChannel(worker);
    // 64 callers share the query while it waits to be written; each holds
    // the answer until the test lets it go.
    const releases = [];
    const holding = (reply) => new Promise((resolve) => { releases.push(() => resolve(reply.state)); });
    const wave = Array.from({ length: 64 }, () => channel.query(5, holding));
    await expect(channel.query(5)).rejects.toMatchObject({ code: 'native_busy' });
    expect(sent.filter((r) => r.type === 'job_query')).toHaveLength(1);
    write();
    // Written: a later caller cannot share an answer older than its call.
    const later = channel.query(5);
    expect(sent.filter((r) => r.type === 'job_query')).toHaveLength(2);
    answers.shift()();
    await flush();
    expect(releases).toHaveLength(64);
    // Answered, but held by its callers: still counted.
    expect(channel.communication()).toMatchObject({ queries: 2, subscribers: 65 });
    for (const release of releases.splice(0, 32)) release();
    await flush();
    expect(channel.communication()).toMatchObject({ queries: 2, subscribers: 33 });
    for (const release of releases.splice(0)) release();
    expect(await Promise.all(wave)).toEqual(Array(64).fill('running'));
    // The query is released once its last caller has finished, never before.
    await flush();
    expect(channel.communication()).toMatchObject({ queries: 1, subscribers: 1 });
    answers.shift()();
    expect(await later).toMatchObject({ job_id: 5 });
    await flush();
    expect(channel.communication()).toMatchObject({ queries: 0, subscribers: 0 });

    // At most 64 queries exist at once, and 64 callers each: 4 096 in all.
    const fill = [];
    for (let job = 100; job < 164; job += 1) {
      for (let caller = 0; caller < 64; caller += 1) fill.push(channel.query(job));
    }
    expect(channel.communication()).toMatchObject({ queries: 64, subscribers: 4096 });
    await expect(channel.query(100)).rejects.toMatchObject({ code: 'native_busy' });
    await expect(channel.query(999)).rejects.toMatchObject({ code: 'native_busy' });
    write();
    for (const answer of answers.splice(0)) answer();
    expect(await Promise.all(fill)).toHaveLength(4096);
    await flush();
    expect(channel.communication()).toMatchObject({ queries: 0, subscribers: 0, peaks: { queries: 64, subscribers: 4096 } });
  });

  it('answers every caller of an independent query the worker refused for exchange capacity as busy, releasing them at once', async () => {
    const { worker } = connection({
      answer: () => { throw new WorkerErrorResponse({ code: 'exchange_capacity', message: 'full', id: null }); },
    });
    const channel = nativeJobChannel(worker);
    const callers = Array.from({ length: 3 }, () => channel.query(5));
    for (const caller of callers) await expect(caller).rejects.toMatchObject({ code: 'native_busy' });
    await flush();
    expect(channel.communication()).toMatchObject({ queries: 0, subscribers: 0 });
    expect(channel.available()).toBe(true);
  });

  it('answers only unsent new work as busy, never control for accepted work, and asks a submission refused for capacity again', async () => {
    let refusals = 0;
    let transportBusy = true;
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') {
          if (transportBusy) throw unsent('busy');
          refusals += 1;
          if (refusals <= 2) throw new WorkerErrorResponse({ code: 'delivery_capacity', message: 'held', id: 1 });
          return { job_id: 8, state: 'queued', owner: '7' };
        }
        return { job_id: fields.job_id, state: 'running' };
      },
    });
    const channel = nativeJobChannel(worker);
    await expect(channel.admit(7, { kind: 'recovery', project: '7' })).rejects.toMatchObject({ code: 'native_busy' });
    expect(channel.available()).toBe(true);
    transportBusy = false;
    expect(await channel.admit(7, { kind: 'recovery', project: '7' })).toBe(8);
    // Each refusal admitted nothing, so each retry is a new submission.
    expect(sent.filter((r) => r.type === 'job_submit').map((r) => r.fields.submission)).toEqual([1, 2, 3, 4]);
    // Control for the accepted job is never refused here.
    const control = await Promise.all(Array.from({ length: 2000 }, () => channel.request('job_query', { job_id: 8 })));
    expect(control).toHaveLength(2000);
    expect(sent.filter((r) => r.type === 'job_query').every((r) => r.owner === '7')).toBe(true);
  });

  it('never asks again a submission refused for exchange capacity, which a client within its exchanges is never refused', async () => {
    const { worker, sent } = connection({
      answer: (type) => {
        if (type === 'job_submit') throw new WorkerErrorResponse({ code: 'exchange_capacity', message: 'full', id: null });
        return {};
      },
    });
    const channel = nativeJobChannel(worker);
    await expect(channel.admit(7, { kind: 'recovery', project: '7' })).rejects.toMatchObject({ code: 'exchange_capacity' });
    expect(sent.filter((r) => r.type === 'job_submit')).toHaveLength(1);
  });

  it('asks a read refused for capacity again, and a read whose result expired before it was retrieved', async () => {
    let views = 0;
    let queries = 0;
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'recovery_view') {
          views += 1;
          if (views === 1) throw new WorkerErrorResponse({ code: 'read_capacity', message: 'full', id: 1 });
          return { read_id: views, state: 'pending', owner: String(views + 10) };
        }
        if (type === 'read_query') {
          queries += 1;
          if (queries === 1) throw new WorkerErrorResponse({ code: 'read_expired', message: 'gone', id: 1 });
          return { read_id: fields.read_id, state: 'completed', result: { type: 'recovery_view', page: PAGE } };
        }
        if (fields.read_id === 2) throw new WorkerErrorResponse({ code: 'read_expired', message: 'gone', id: 1 });
        return { read_id: fields.read_id, state: 'released' };
      },
    });
    const channel = nativeJobChannel(worker);
    expect(await channel.read('recovery_view', SCOPE, { pollMs: 0 })).toMatchObject({ page: PAGE });
    expect(sent.map((r) => r.type)).toEqual([
      'recovery_view', 'recovery_view', 'read_query', 'read_release', 'recovery_view', 'read_query', 'read_release',
    ]);
    // The expired read's owner ended with it; the second read's was presented.
    expect(sent.filter((r) => r.type !== 'recovery_view').map((r) => r.owner ?? null)).toEqual(['12', null, '13', '13']);
    expect(channel.communication()).toMatchObject({ readOwners: 0 });
  });

  it('keeps Backup reads within their share of the read slots and waiting places, serving ordinary reads past waiting Backup reads', async () => {
    // Backup reads stay pending until released; ordinary reads complete.
    let holdBackups = true;
    let next = 0;
    const kinds = new Map();
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'backup_inspect' || type === 'recovery_view') {
          next += 1;
          kinds.set(next, type);
          return { read_id: next, state: 'pending', owner: String(100 + next) };
        }
        if (type === 'read_query') {
          if (holdBackups && kinds.get(fields.read_id) === 'backup_inspect') return { read_id: fields.read_id, state: 'pending' };
          const kind = kinds.get(fields.read_id);
          const result = kind === 'recovery_view'
            ? { type: kind, page: PAGE }
            : { type: kind, filename: 'creatorcrate-2026-01-05T000000Z.sqlite', entry: null, verification: null };
          return { read_id: fields.read_id, state: 'completed', result };
        }
        return { read_id: fields.read_id, state: 'released' };
      },
    });
    const channel = nativeJobChannel(worker);
    const inspect = () => channel.read('backup_inspect', { filename: 'creatorcrate-2026-01-05T000000Z.sqlite' }, { pollMs: 1 });
    // Four Backup reads are sent; the rest wait, never sent, up to their
    // share of the waiting places; beyond it they are busy at once.
    const backups = Array.from({ length: 4 + 32 }, () => inspect());
    for (let i = 0; i < 5; i += 1) await flush();
    expect(sent.filter((r) => r.type === 'backup_inspect')).toHaveLength(4);
    expect(channel.communication()).toMatchObject({ readsInFlight: 4, backupReadsInFlight: 4, readWaiters: 32 });
    await expect(inspect()).rejects.toMatchObject({ code: 'native_busy' });
    // Ordinary reads are sent at once past the waiting Backup reads.
    const ordinary = await Promise.all(Array.from({ length: 4 }, () => channel.read('recovery_view', SCOPE, { pollMs: 1 })));
    expect(ordinary).toEqual(Array.from({ length: 4 }, () => expect.objectContaining({ page: PAGE })));
    // Released, the waiting Backup reads are sent four at a time and settle.
    holdBackups = false;
    const settled = await Promise.all(backups);
    expect(settled.every((result) => result.filename === 'creatorcrate-2026-01-05T000000Z.sqlite' && result.entry === null)).toBe(true);
    expect(sent.filter((r) => r.type === 'backup_inspect')).toHaveLength(36);
    expect(channel.communication()).toMatchObject({ readsInFlight: 0, backupReadsInFlight: 0, readWaiters: 0, readOwners: 0 });
  });

  it('fences admission before anything waits and retires within one budget without waiting for the shutdown exchange', async () => {
    const order = [];
    const { worker } = connection({
      answer: (type, fields) => {
        if (type === 'engine_shutdown') return new Promise(() => {});
        return { job_id: fields.job_id, kind: 'recovery', project: '7', state: 'running' };
      },
    });
    Object.assign(worker, {
      terminationReserveMs: 200,
      exited: new Promise(() => {}),
      diagnostics: () => ({ stderr: 'job 4 recovery still running', stderrBytes: 28, stderrTruncated: false }),
      fence() { order.push('fence'); },
      close(options) {
        order.push({ type: 'close', ...options });
        worker.state = 'closing';
        return new Promise(() => {});
      },
    });
    const relay = worker.jobRequest;
    worker.jobRequest = (type, fields, options) => {
      if (type === 'engine_shutdown') order.push({ type, ...fields });
      return relay(type, fields, options);
    };
    const channel = nativeJobChannel(worker);
    const reservation = channel.reserve(7);
    const following = channel.followUngated(4, { registration: null, pollMs: 5, projectId: 7 }).catch((err) => err);
    const began = performance.now();
    const shutting = channel.shutdown({ budgetMs: 1000 });
    // Synchronously: the fence, then the shutdown handed to the transport.
    expect(order.slice(0, 2).map((step) => step.type ?? step)).toEqual(['fence', 'engine_shutdown']);
    expect(channel.available()).toBe(false);
    expect(() => channel.reserve(8)).toThrow(expect.objectContaining({ code: 'native_unavailable' }));
    const report = await shutting;
    const elapsed = performance.now() - began;
    expect(elapsed).toBeGreaterThanOrEqual(950);
    expect(elapsed).toBeLessThan(1300);
    const shutdown = order.find((step) => step.type === 'engine_shutdown');
    expect(shutdown.budget_ms).toBeGreaterThan(250);
    expect(shutdown.budget_ms).toBeLessThanOrEqual(300);
    const close = order.find((step) => step.type === 'close');
    expect(close.deadline - began).toBeGreaterThan(990);
    expect(close.deadline - began).toBeLessThan(1010);
    expect(report).toEqual({
      complete: false,
      exit: null,
      unconfirmed: true,
      incomplete: false,
      answered: false,
      retirement: null,
      outstanding: { deliveries: 1, jobs: [{ jobId: 4, projectId: 7 }], results: [] },
      diagnostics: { stderr: 'job 4 recovery still running', stderrBytes: 28, stderrTruncated: false },
    });
    // A later shutdown returns the same report; nothing extends the first.
    expect(await channel.shutdown({ budgetMs: 60_000 })).toBe(report);
    expect(channel.busy()).toBe(true);
    reservation.release();
    expect(await Promise.race([following, new Promise((resolve) => { setTimeout(resolve, 50, 'waiting'); })]))
      .toBe('waiting');
  });

  it('reports the retirement the worker answered when it answered', async () => {
    const { worker } = connection({
      answer: (type, fields) => ({ admission: 'stopping', retirement: { remaining_ms: fields.budget_ms, issuing: 0, writing: 0 } }),
    });
    let exit;
    Object.assign(worker, {
      terminationReserveMs: 0,
      exited: new Promise((resolve) => { exit = resolve; }),
      close() { exit({ code: 0, signal: null }); return worker.exited; },
    });
    const report = await nativeJobChannel(worker).shutdown({ budgetMs: 600 });
    expect(report).toMatchObject({ complete: true, answered: true, retirement: { issuing: 0, writing: 0 } });
  });
});

// Active delivery owners (D3-2-C-C1-F2): reserved before a submission is
// written, bound to the job accepted, ended only by the record's release or
// the worker no longer recording the job, and never more than the 256 the
// worker's active-delivery descriptors provide.
describe('native delivery owners', () => {
  const recoveryJob = { kind: 'recovery', project: '7' };

  it('reserves an owner before each submission, never tracks more than 256, and reuses one only once released', async () => {
    let next = 0;
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') {
          next += 1;
          return { job_id: next, state: 'queued', owner: String(1000 + next) };
        }
        // Job 1 bears a result: its release passes its ownership on.
        if (type === 'job_release' && fields.job_id === 1) return { job_id: 1, state: 'succeeded', owner: '5001' };
        if (type === 'job_release') return { job_id: fields.job_id, state: 'failed' };
        return { job_id: fields.job_id, state: 'succeeded' };
      },
    });
    const channel = nativeJobChannel(worker);
    const written = () => sent.filter((r) => r.type === 'job_submit').length;
    const ids = await Promise.all(Array.from({ length: 256 }, () => channel.admit(7, recoveryJob)));
    expect(new Set(ids).size).toBe(256);
    expect(channel.communication()).toMatchObject({ owned: 256, ownerReservations: 0, peaks: { activeOwners: 256 } });

    // Every owner held: further new work waits unwritten.
    const waiting = channel.admit(7, recoveryJob);
    await flush();
    expect(written()).toBe(256);
    // Terminal jobs keep their owners, and their control and release need no grant.
    expect(await channel.request('job_query', { job_id: 2 }, (reply) => reply.state)).toBe('succeeded');
    expect(sent.at(-1)).toMatchObject({ type: 'job_query', owner: '1002' });
    expect(channel.communication()).toMatchObject({ owned: 256 });
    // Job 1's release passes its ownership to its retained result, which keeps
    // its own owner; the active owner it frees is reused.
    await channel.request('job_release', { job_id: 1 });
    expect(sent.at(-1)).toMatchObject({ type: 'job_release', owner: '1001' });
    expect(await waiting).toBe(257);
    expect(written()).toBe(257);
    expect(channel.retainedResult(1)).toMatchObject({ disposition: 'retained' });
    expect(channel.communication()).toMatchObject({ owned: 256, retained: 1, ownerReservations: 0 });

    // Full again: no owner is evicted for new work, which is answered busy.
    await expect(channel.admit(7, recoveryJob)).rejects.toMatchObject({ code: 'native_busy' });
    expect(written()).toBe(257);
    for (const jobId of [2, 3, 256, 257]) {
      await channel.request('job_query', { job_id: jobId });
      expect(sent.at(-1).owner).toBe(String(1000 + jobId));
    }
    // A failed job bearing no result ends its owner with its release.
    await channel.request('job_release', { job_id: 2 });
    expect(await channel.admit(7, recoveryJob)).toBe(258);
    expect(channel.communication()).toMatchObject({
      owned: 256, ownerReservations: 0, retained: 1, peaks: { activeOwners: 256, owned: 256 },
    });
  });

  it('ends a reservation the worker refused or that was never written, and keeps one whose acceptance is unknown', async () => {
    let mode = 'capacity';
    let capacity = 0;
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type !== 'job_submit') return { job_id: fields.job_id, state: 'running' };
        if (mode === 'capacity' && (capacity += 1) <= 2) {
          throw new WorkerErrorResponse({ code: 'delivery_capacity', message: 'held', id: 1 });
        }
        if (mode === 'capacity') return { job_id: 1, state: 'queued', owner: '71' };
        if (mode === 'refused') throw new WorkerErrorResponse({ code: 'invalid_job', message: 'no', id: 1 });
        if (mode === 'unsent') throw unsent('invalid_request');
        throw new NativeWorkerError('closed', 'the native worker connection was closed');
      },
    });
    Object.assign(worker, { exited: Promise.resolve({ code: 0, signal: null }), close() { sent.push({ type: 'close' }); return worker.exited; } });
    const channel = nativeJobChannel(worker);
    // Refused for capacity twice, then accepted: one owner, no reservation left.
    expect(await channel.admit(7, recoveryJob)).toBe(1);
    expect(channel.communication()).toMatchObject({ owned: 1, ownerReservations: 0 });
    mode = 'refused';
    await expect(channel.admit(7, recoveryJob)).rejects.toMatchObject({ code: 'invalid_job' });
    expect(channel.communication()).toMatchObject({ owned: 1, ownerReservations: 0 });
    mode = 'unsent';
    await expect(channel.admit(7, recoveryJob)).rejects.toMatchObject({ code: 'invalid_request' });
    expect(channel.communication()).toMatchObject({ owned: 1, ownerReservations: 0 });
    // The reply lost: the job may have been accepted, so its owner stays
    // reserved, nothing is replayed and the session is retired.
    mode = 'lost';
    await expect(channel.admit(7, recoveryJob)).rejects.toMatchObject({ code: 'interrupted' });
    expect(channel.communication()).toMatchObject({ owned: 1, ownerReservations: 1 });
    expect(sent.filter((r) => r.type === 'job_submit')).toHaveLength(6);
    expect(sent.at(-1)).toEqual({ type: 'close' });
    expect(channel.available()).toBe(false);
  });

  // The worker accepts the specification of a job whose project is taken, and
  // the job waits: stopped before it began, it closes its gate.
  it.each([['closed', false], ['authorized', true]])('a job cancelled with its gate %s was carried out: %s', async (gate, authorized) => {
    let queries = 0;
    const { worker } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') return { job_id: fields.submission, state: 'queued', owner: '100' };
        if (type === 'job_proceed') return { job_id: fields.job_id, state: 'running', gate: { state: 'authorized' } };
        if (type === 'job_query') {
          queries += 1;
          return queries <= 2
            ? { job_id: fields.job_id, state: 'running', gate: { state: 'waiting', token: 't', received: 0 } }
            : { job_id: fields.job_id, state: 'cancelled', gate: { state: gate } };
        }
        return { job_id: fields.job_id, state: 'cancelled' };
      },
    });
    const channel = nativeJobChannel(worker);
    const jobId = await channel.admit(7, recoveryJob);
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    const state = await channel.follow(delivery, {
      projectId: 7, jobId, registration: null, pollMs: 0,
      prepare: async () => ({ text: '', paths: 0 }), consume: (reply) => reply.state,
    });
    expect([state, delivery.authorized, delivery.refusal]).toEqual(['cancelled', authorized, undefined]);
  });

  it('releases a releasing delivery whose job settled while queued, and never ends an owner because its job is terminal', async () => {
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') return { job_id: fields.submission, state: 'queued', owner: String(100 + fields.submission) };
        return { job_id: fields.job_id, state: 'cancelled' };
      },
    });
    const channel = nativeJobChannel(worker);
    const deliver = async (release) => {
      const jobId = await channel.admit(7, recoveryJob);
      const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release };
      const state = await channel.follow(delivery, {
        projectId: 7,
        jobId,
        prepare: async () => { throw new Error('a job stopped while queued is never prepared'); },
        registration: null,
        pollMs: 0,
        consume: (reply) => reply.state,
      });
      return { jobId, state };
    };
    const kept = await deliver(false);
    expect(kept.state).toBe('cancelled');
    expect(channel.communication()).toMatchObject({ owned: 1 });
    expect(sent.filter((r) => r.type === 'job_release')).toHaveLength(0);
    const released = await deliver(true);
    expect(released.state).toBe('cancelled');
    expect(sent.filter((r) => r.type === 'job_release').map((r) => [r.fields.job_id, r.owner])).toEqual([[2, '102']]);
    expect(channel.communication()).toMatchObject({ owned: 1 });
    // A caller that keeps its record held releases it itself.
    await channel.request('job_release', { job_id: kept.jobId });
    expect(sent.at(-1)).toMatchObject({ type: 'job_release', owner: '101' });
    expect(channel.communication()).toMatchObject({ owned: 0, ownerReservations: 0 });
  });

  it('hands a releasing delivery the retained result its job bore when it settled while queued, and null when it bore none', async () => {
    const { worker, sent } = connection({
      answer: (type, fields) => {
        if (type === 'job_submit') return { job_id: fields.submission, state: 'queued', owner: String(100 + fields.submission) };
        // Job 1 bears a result: its release passes the ownership on to it.
        if (type === 'job_release' && fields.job_id === 1) return { job_id: 1, state: 'cancelled', owner: '700' };
        return { job_id: fields.job_id, state: 'cancelled' };
      },
    });
    const channel = nativeJobChannel(worker);
    const deliver = async () => {
      const jobId = await channel.admit(7, recoveryJob);
      const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
      const state = await channel.follow(delivery, {
        projectId: 7,
        jobId,
        prepare: async () => { throw new Error('a job stopped while queued is never prepared'); },
        registration: null,
        pollMs: 0,
        consume: (reply) => reply.state,
      });
      return { jobId, state, delivery };
    };
    const bore = await deliver();
    expect(bore.state).toBe('cancelled');
    expect(bore.delivery.result).toBe(channel.retainedResult(1));
    expect(bore.delivery.result).toMatchObject({ jobId: 1, result: { session: '42', job: '1' }, disposition: 'retained' });
    const none = await deliver();
    expect(none.state).toBe('cancelled');
    expect(none.delivery.result).toBeNull();
    // Handing it over neither acknowledges nor surrenders it.
    expect(sent.filter((r) => r.type === 'result_release')).toHaveLength(0);
    expect(channel.communication()).toMatchObject({ owned: 0, retained: 1 });
    expect(sent.filter((r) => r.type === 'job_release').map((r) => [r.fields.job_id, r.owner])).toEqual([[1, '101'], [2, '102']]);
    // The retained owner stays usable: its status presents the result's token.
    await bore.delivery.result.status();
    expect(sent.at(-1)).toMatchObject({ type: 'job_status', owner: '700' });
  });

  it('ends the owner of a job the worker no longer records, whichever request about it learned so', async () => {
    const { worker, sent } = connection({
      answer: (type) => {
        if (type === 'job_submit') return { job_id: 1, state: 'queued', owner: '9' };
        throw new WorkerErrorResponse({ code: 'job_expired', message: 'job 1 is no longer retained', id: 2 });
      },
    });
    const channel = nativeJobChannel(worker);
    await channel.admit(7, recoveryJob);
    await expect(channel.request('job_cancel', { job_id: 1 })).rejects.toMatchObject({ code: 'job_expired' });
    expect(sent.at(-1)).toMatchObject({ type: 'job_cancel', owner: '9' });
    expect(channel.communication()).toMatchObject({ owned: 0 });
  });
});

describe('native retained results', () => {
  const SESSION = '18446744073709551615';
  // A worker whose job 1 bears a result: compact status until it is sealed,
  // then a release passing its ownership, then the page `pages(start)` holds
  // for each read, sequenced as the worker's cursor does: a forward page
  // takes the next sequence, a repeat of the last page its sequence again.
  // `publish(fields)` answers the report's publication: the summary of a
  // published report, an Error to throw, or by default the refusal of a job
  // that reserved no report.
  function bearing({
    pages,
    release = () => ({ how: 'acknowledged', repeated: false }),
    publish = () => new WorkerErrorResponse({ code: 'report_absent', message: 'no report', id: null }),
    reports = () => { throw new Error('no report request expected'); },
  }) {
    const reads = [];
    let statuses = 0;
    let nextSequence = 0;
    let previous = null;
    const { worker, sent } = connection({
      session: SESSION,
      answer: (type, fields, options, record) => {
        if (type === 'job_submit') return { job_id: 1, state: 'queued', owner: '500' };
        if (type === 'job_status') {
          statuses += 1;
          const done = statuses > 1;
          return {
            job_id: 1, state: done ? 'succeeded' : 'running', stop_requested: false,
            progress: { completed: '0', total: '0' },
            result: { session: SESSION, job: '1', state: done ? 'available' : 'pending' },
          };
        }
        if (type === 'job_release') return { job_id: 1, state: 'succeeded', owner: '600' };
        if (type === 'result_read') {
          reads.push(fields);
          const start = fields.restart || fields.start === undefined ? BEGIN : fields.start;
          let sequence;
          if (!fields.restart && previous !== null && fields.start === previous.start) sequence = previous.sequence;
          else {
            sequence = nextSequence;
            nextSequence += 1;
          }
          previous = { sequence, start };
          const page = { ...pages(start), sequence, start };
          return { payload: pagePayload({ id: record.id, jobId: 1, session: SESSION, ...page }), id: record.id };
        }
        if (type === 'result_release') {
          const outcome = release(fields);
          if (outcome instanceof Error) throw outcome;
          return { job_id: 1, result: fields.result, ...outcome };
        }
        if (type === 'result_publish_report') {
          const outcome = publish(fields);
          if (outcome instanceof Error) throw outcome;
          return { job_id: 1, result: fields.result, replayed: false, summary: outcome };
        }
        if (type === 'report_read' || type === 'report_release') {
          const outcome = reports(type, fields);
          if (outcome instanceof Error) throw outcome;
          // A page arrives as the worker's raw frame payload.
          if (type === 'report_read') return { payload: reportPayload(record.id, 1, fields.result, outcome), id: record.id };
          return { job_id: 1, result: fields.result, ...outcome };
        }
        throw new Error(`unexpected ${type}`);
      },
    });
    return { worker, sent, reads };
  }

  const SUMMARY = Object.freeze({
    operation: 'archive_create', project: 7, state: 'succeeded', outputs: 1, counts: { published: 1 },
    sources: 2, members: 2, diagnostics: 0, registered: true, registration: null, conditions: 0, bytes: 900,
  });

  it('acknowledges a result only after its report is published, and reads the report by page until the worker no longer retains it', async () => {
    const pageReads = [];
    const { worker, sent } = bearing({
      pages: twoPages,
      publish: () => SUMMARY,
      reports: (type, fields) => {
        if (type === 'report_release') return {};
        pageReads.push(fields);
        if (pageReads.length > 1) return new WorkerErrorResponse({ code: 'report_unknown', message: 'evicted', id: null });
        return { section: fields.section, items: [{ ordinal: 0, path: 'a.png' }], total: 2, next: { position: 1, offset: 0 }, summary: SUMMARY };
      },
    });
    const channel = nativeJobChannel(worker);
    const observed = [];
    channel.observeReports((record) => observed.push(record));
    const jobId = await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(jobId, { pollMs: 0, consume: (reply) => reply.result.state });
    expect(channel.report(jobId)).toBeNull();
    expect(await result.consume(recordingSink())).toMatchObject({ how: 'acknowledged' });
    const steps = sent.map((r) => r.type).filter((type) => ['result_publish_report', 'result_release'].includes(type));
    expect(steps).toEqual(['result_publish_report', 'result_release']);
    expect(sent.find((r) => r.type === 'result_publish_report')).toMatchObject({ owner: '600', fields: { job_id: 1 } });
    expect(result.report).toEqual({ state: 'published', summary: SUMMARY });
    expect(channel.report(jobId)).toMatchObject({ jobId, expired: false, summary: SUMMARY });

    const page = await channel.readReport(jobId, { section: 'sources' });
    expect(page).toMatchObject({ section: 'sources', total: 2, next: { position: 1, offset: 0 }, summary: SUMMARY });
    expect(JSON.parse(page.body.toString())).toEqual({
      section: 'sources', total: 2, next: { position: 1, offset: 0 }, summary: SUMMARY, items: [{ ordinal: 0, path: 'a.png' }],
    });
    expect(pageReads[0]).toEqual({ job_id: 1, result: { session: SESSION, job: '1' }, section: 'sources' });
    expect(sent.find((r) => r.type === 'report_read')).toMatchObject({ owner: undefined, raw: true });
    await expect(channel.readReport(jobId, { section: 'sources', cursor: page.next })).rejects.toMatchObject({ code: 'report_unknown' });
    expect(channel.report(jobId)).toMatchObject({ expired: true });
    await expect(channel.readReport(jobId, { section: 'sources' })).rejects.toMatchObject({ code: 'report_expired' });
    expect(pageReads).toHaveLength(2);
    expect(observed.map((record) => record.expired)).toEqual([false, true]);
  });

  it('takes a report page from its raw frame only when it answers exactly what was asked', () => {
    const result = { session: SESSION, job: '1' };
    const head = { section: 'members', total: 3, next: null, summary: SUMMARY, items: [{ name: 'a",items":[x' }] };
    const asked = { id: 4, jobId: 1, result, section: 'members' };
    const page = reportPageOf(reportPayload(4, 1, result, head), asked);
    expect(JSON.parse(page.body.toString())).toEqual(head);
    expect(page).toMatchObject({ section: 'members', total: 3, next: null });
    const refused = [
      reportPayload(5, 1, result, head),
      reportPayload(4, 2, result, head),
      reportPayload(4, 1, { session: SESSION, job: '2' }, head),
      reportPayload(4, 1, result, { ...head, section: 'sources' }),
      reportPayload(4, 1, result, { ...head, total: -1 }),
      reportPayload(4, 1, result, { ...head, next: { position: 'x', offset: 0 } }),
      reportPayload(4, 1, result, head).subarray(0, 40),
      Buffer.from('{"type":"report_page"}'),
    ];
    for (const payload of refused) {
      expect(() => reportPageOf(payload, asked)).toThrow(/invalid report page/);
    }
  });

  it('acknowledges a result whose job reserved no report once the worker confirms its absence', async () => {
    const { worker, sent } = bearing({ pages: twoPages });
    const channel = nativeJobChannel(worker);
    const jobId = await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(jobId, { pollMs: 0, consume: (reply) => reply.result.state });
    expect(await result.consume(recordingSink())).toMatchObject({ how: 'acknowledged' });
    expect(result.report).toEqual({ state: 'absent' });
    expect(channel.report(jobId)).toBeNull();
    expect(sent.filter((r) => r.type === 'result_publish_report')).toHaveLength(1);
  });

  it('acknowledges nothing while a publication is unconfirmed, keeps it uncertain, and confirms it by asking again', async () => {
    let publications = 0;
    const { worker, sent } = bearing({
      pages: twoPages,
      publish: () => {
        publications += 1;
        if (publications === 1) return new NativeWorkerError('request_timeout', 'no reply');
        if (publications === 2) return new WorkerErrorResponse({ code: 'report_failed', message: 'busy', id: null });
        return SUMMARY;
      },
    });
    const channel = nativeJobChannel(worker);
    const jobId = await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(jobId, { pollMs: 0, consume: (reply) => reply.result.state });
    await expect(result.consume(recordingSink())).rejects.toMatchObject({ code: 'request_timeout' });
    expect(result.report).toEqual({ state: 'uncertain' });
    expect(result.disposition).toBe('retained');
    // A refusal establishes nothing about the earlier attempt: still uncertain.
    await expect(result.consume(recordingSink())).rejects.toMatchObject({ code: 'report_failed' });
    expect(result.report).toEqual({ state: 'uncertain' });
    expect(sent.filter((r) => r.type === 'result_release')).toHaveLength(0);
    expect(await result.consume(recordingSink())).toMatchObject({ how: 'acknowledged' });
    expect(result.report).toEqual({ state: 'published', summary: SUMMARY });
    expect(sent.filter((r) => r.type === 'result_publish_report')).toHaveLength(3);
  });

  // Two pages: a text continued across them, offsets in UTF-8 bytes.
  const twoPages = (start) => (start === BEGIN
    ? { segments: [['state', [], 'k', 'failed'], ['failure', [], 't', '0', '11', 'héllo😀']], next: position(1, 10) }
    : { segments: [['failure', [], 't', '10', '11', '!'], ['payload', [], 'n']] });

  function recordingSink({ failAt = null } = {}) {
    const facts = [];
    const events = [];
    let failures = failAt === null ? 0 : 1;
    return {
      facts,
      events,
      segment(fact) {
        if (failures > 0 && facts.length === failAt) {
          failures -= 1;
          throw new Error('destination unavailable');
        }
        facts.push(fact);
      },
      page(boundary) { events.push(['page', boundary.sequence, boundary.complete]); },
      async finish(progress) { events.push(['finish', progress.pages, progress.facts]); },
      restart() { facts.length = 0; events.push(['restart']); },
    };
  }

  it('follows compact status, passes ownership by release, and acknowledges only after a complete consumption and an explicit finish', async () => {
    const { worker, sent } = bearing({ pages: twoPages });
    const channel = nativeJobChannel(worker);
    const jobId = await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { status, result } = await channel.followResult(jobId, { pollMs: 0, consume: (reply) => reply.result.state });
    expect(status).toBe('available');
    expect(sent.filter((r) => r.type === 'job_status').every((r) => r.owner === '500')).toBe(true);
    expect(sent.find((r) => r.type === 'job_release').owner).toBe('500');
    const sink = recordingSink();
    const order = [];
    const finish = sink.finish;
    sink.finish = async (progress) => { order.push('finish'); await finish(progress); };
    const relay = worker.jobRequest;
    worker.jobRequest = (type, fields, options) => {
      if (type === 'result_release') order.push('release');
      return relay(type, fields, options);
    };
    expect(await result.consume(sink)).toEqual({ how: 'acknowledged', repeated: false, result: { session: SESSION, job: '1' } });
    expect(order).toEqual(['finish', 'release']);
    expect(sink.facts.map((fact) => fact.kind)).toEqual(['k', 't', 't', 'n']);
    expect(sink.facts.filter((fact) => fact.kind === 't').map((fact) => fact.value.text).join('')).toBe('héllo😀!');
    expect(sink.events).toEqual([['page', '0', false], ['page', '1', true], ['finish', 2, 4]]);
    const reads = sent.filter((r) => r.type === 'result_read');
    expect(reads.map((r) => [r.owner, r.raw, r.fields.start ?? null])).toEqual([['600', true, null], ['600', true, position(1, 10)]]);
    expect(sent.at(-1)).toMatchObject({ type: 'result_release', owner: '600', fields: { how: 'acknowledged' } });
    expect(result.disposition).toBe('acknowledged');
    expect(channel.communication()).toMatchObject({ retained: 0, consumers: 0, peaks: { consumers: 1 } });
  });

  it('resumes after a destination failure without delivering any fact twice, and restarts only a replay-safe destination', async () => {
    const { worker, reads } = bearing({ pages: twoPages });
    const channel = nativeJobChannel(worker);
    await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(1, { pollMs: 0 });
    const sink = recordingSink({ failAt: 1 });
    await expect(result.consume(sink)).rejects.toThrow('destination unavailable');
    expect(result.disposition).toBe('retained');
    // Resumed: the first page again (repeated by its start), its accepted fact skipped.
    await result.consume(sink);
    expect(reads.map((fields) => fields.start ?? null)).toEqual([null, BEGIN, position(1, 10)]);
    expect(sink.facts.map((fact) => `${fact.member}:${fact.kind}`)).toEqual(['state:k', 'failure:t', 'failure:t', 'payload:n']);

    // A restart without a replay-safe destination is refused, and changes nothing.
    const { worker: second } = bearing({ pages: twoPages });
    const other = nativeJobChannel(second);
    await other.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result: unfinished } = await other.followResult(1, { pollMs: 0 });
    const plain = recordingSink({ failAt: 3 });
    await expect(unfinished.consume(plain)).rejects.toThrow('destination unavailable');
    const { restart, ...unsafe } = plain;
    await expect(unfinished.consume(unsafe, { restart: true })).rejects.toMatchObject({ code: 'restart_unsafe' });
    expect(await unfinished.consume(plain, { restart: true })).toMatchObject({ how: 'acknowledged' });
    expect(plain.events.filter((event) => event[0] === 'restart')).toHaveLength(1);
    expect(plain.facts).toHaveLength(4);
  });

  // A result bearing `twoPages`, followed to retained ownership; `intercept`
  // may answer a request in the worker's stead (returning undefined passes it on).
  async function retainedTwoPages({ intercept } = {}) {
    const fixture = bearing({ pages: twoPages });
    const relay = fixture.worker.jobRequest;
    fixture.worker.jobRequest = (type, fields, options) => {
      const instead = intercept?.(type, fields, options, relay);
      return instead === undefined ? relay(type, fields, options) : instead;
    };
    const channel = nativeJobChannel(fixture.worker);
    await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(1, { pollMs: 0 });
    return { ...fixture, channel, result };
  }
  const failingFinish = (sink) => {
    const finish = sink.finish;
    let fail = true;
    sink.finish = async (progress) => {
      if (fail) {
        fail = false;
        throw new Error('finish failed');
      }
      await finish(progress);
    };
    return sink;
  };
  const readsOf = (reads) => reads.map((fields) => (fields.restart ? 'restart' : fields.start ?? null));
  const releases = (sent) => sent.filter((r) => r.type === 'result_release');

  it('restarts a completely consumed result whose finish failed, reading every restarted page before finishing and acknowledging', async () => {
    const { sent, reads, worker, result } = await retainedTwoPages();
    const first = failingFinish(recordingSink());
    await expect(result.consume(first)).rejects.toThrow('finish failed');
    expect(first.events).toEqual([['page', '0', false], ['page', '1', true]]);
    expect(result.disposition).toBe('retained');
    expect(releases(sent)).toHaveLength(0);
    // A fresh replay-safe destination: it must receive the whole result again.
    const fresh = recordingSink();
    const order = [];
    const finish = fresh.finish;
    fresh.finish = async (progress) => { order.push('finish'); await finish(progress); };
    const relay = worker.jobRequest;
    worker.jobRequest = (type, fields, options) => {
      if (type === 'result_release') order.push('release');
      return relay(type, fields, options);
    };
    expect(await result.consume(fresh, { restart: true })).toMatchObject({ how: 'acknowledged' });
    expect(readsOf(reads)).toEqual([null, position(1, 10), 'restart', position(1, 10)]);
    expect(fresh.events).toEqual([['restart'], ['page', '2', false], ['page', '3', true], ['finish', 2, 4]]);
    expect(fresh.facts.map((fact) => `${fact.member}:${fact.kind}`)).toEqual(['state:k', 'failure:t', 'failure:t', 'payload:n']);
    expect(order).toEqual(['finish', 'release']);
    expect(releases(sent)).toHaveLength(1);
    expect(result.disposition).toBe('acknowledged');
  });

  it('retries a failed finish without reading the result again, and finishes a traversal only once', async () => {
    const { sent, reads, result } = await retainedTwoPages();
    const sink = failingFinish(recordingSink());
    await expect(result.consume(sink)).rejects.toThrow('finish failed');
    expect(await result.consume(sink)).toMatchObject({ how: 'acknowledged' });
    expect(readsOf(reads)).toEqual([null, position(1, 10)]);
    expect(sink.events).toEqual([['page', '0', false], ['page', '1', true], ['finish', 2, 4]]);
    expect(releases(sent)).toHaveLength(1);
  });

  it('withdraws a restart that was never sent, so a later consumption resumes instead of restarting', async () => {
    let refuse = true;
    const { sent, reads, result } = await retainedTwoPages({
      intercept: (type, fields) => {
        if (type !== 'result_read' || !fields.restart || !refuse) return undefined;
        refuse = false;
        return Promise.reject(unsent('closed'));
      },
    });
    // The second page fails part way: one of its facts was accepted.
    const sink = recordingSink({ failAt: 3 });
    await expect(result.consume(sink)).rejects.toThrow('destination unavailable');
    await expect(result.consume(recordingSink(), { restart: true })).rejects.toMatchObject({ code: 'closed' });
    expect(readsOf(reads)).toEqual([null, position(1, 10)]);
    // Without a restart: the second page repeated, its accepted fact skipped.
    expect(await result.consume(sink)).toMatchObject({ how: 'acknowledged' });
    expect(readsOf(reads)).toEqual([null, position(1, 10), position(1, 10)]);
    expect(sink.events.filter((event) => event[0] === 'restart')).toHaveLength(0);
    expect(sink.facts.map((fact) => `${fact.member}:${fact.kind}`)).toEqual(['state:k', 'failure:t', 'failure:t', 'payload:n']);
    expect(releases(sent)).toHaveLength(1);
  });

  it('keeps a restart the worker refused retryable, and one that may have reached its cursor required', async () => {
    let answer = 'refuse';
    const { sent, reads, result } = await retainedTwoPages({
      intercept: (type, fields) => {
        if (type !== 'result_read' || !fields.restart) return undefined;
        if (answer === 'refuse') {
          answer = 'lose';
          return Promise.reject(new WorkerErrorResponse({ code: 'result_page_refused', message: 'refused', id: 9 }));
        }
        if (answer === 'lose') {
          // Written, and no reply: whether the cursor started over is unknown.
          answer = null;
          return Promise.reject(new NativeWorkerError('request_timeout', 'no reply'));
        }
        return undefined;
      },
    });
    const first = failingFinish(recordingSink());
    await expect(result.consume(first)).rejects.toThrow('finish failed');
    const fresh = recordingSink();
    await expect(result.consume(fresh, { restart: true })).rejects.toMatchObject({ code: 'result_page_refused' });
    await expect(result.consume(fresh, { restart: true })).rejects.toMatchObject({ code: 'request_timeout' });
    // Not taken as unsent: neither the old destination's finish nor an
    // acknowledgement, and nothing is sent.
    const before = sent.length;
    await expect(result.consume(first)).rejects.toMatchObject({ code: 'restart_required' });
    expect(sent).toHaveLength(before);
    expect(releases(sent)).toHaveLength(0);
    expect(result.disposition).toBe('retained');
    expect(await result.consume(fresh, { restart: true })).toMatchObject({ how: 'acknowledged' });
    expect(readsOf(reads)).toEqual([null, position(1, 10), 'restart', position(1, 10)]);
    expect(fresh.events).toEqual([['restart'], ['page', '2', false], ['page', '3', true], ['finish', 2, 4]]);
  });

  // A restart whose first attempt was written with no reply stays required
  // when later attempts end unsent or refused: the earlier one may have moved
  // the cursor, so an ordinary consumption neither finishes nor acknowledges.
  for (const [label, later] of [
    ['never written', () => Promise.reject(unsent('closed'))],
    ['refused by the worker', () => Promise.reject(new WorkerErrorResponse({ code: 'result_page_refused', message: 'refused', id: 9 }))],
  ]) {
    it(`keeps a restart of unknown outcome required after later attempts ${label}, repeatedly`, async () => {
      const answers = ['lose', 'later', 'later', 'later'];
      const requests = [];
      const { sent, reads, result } = await retainedTwoPages({
        intercept: (type, fields) => {
          requests.push(type);
          if (type !== 'result_read' || !fields.restart) return undefined;
          const answer = answers.shift();
          if (answer === 'lose') return Promise.reject(new NativeWorkerError('request_timeout', 'no reply'));
          if (answer === 'later') return later();
          return undefined;
        },
      });
      const first = failingFinish(recordingSink());
      await expect(result.consume(first)).rejects.toThrow('finish failed');
      expect(first.events).toEqual([['page', '0', false], ['page', '1', true]]);
      const fresh = recordingSink();
      await expect(result.consume(fresh, { restart: true })).rejects.toMatchObject({ code: 'request_timeout' });
      for (let attempt = 0; attempt < 3; attempt += 1) {
        await expect(result.consume(fresh, { restart: true })).rejects.toBeTruthy();
        const before = requests.length;
        const sentBefore = sent.length;
        // The completed earlier traversal is not finished, and nothing is sent.
        await expect(result.consume(first)).rejects.toMatchObject({ code: 'restart_required' });
        expect(requests).toHaveLength(before);
        expect(sent).toHaveLength(sentBefore);
        expect(first.events).toEqual([['page', '0', false], ['page', '1', true]]);
        expect(releases(sent)).toHaveLength(0);
        expect(result.disposition).toBe('retained');
      }
      expect(answers).toEqual([]);
      expect(fresh.events).toEqual([]);
      // Only a validated restart finishes: every page again, then the release.
      expect(await result.consume(fresh, { restart: true })).toMatchObject({ how: 'acknowledged' });
      expect(readsOf(reads)).toEqual([null, position(1, 10), 'restart', position(1, 10)]);
      expect(fresh.events).toEqual([['restart'], ['page', '2', false], ['page', '3', true], ['finish', 2, 4]]);
      expect(first.events).toEqual([['page', '0', false], ['page', '1', true]]);
      expect(releases(sent)).toHaveLength(1);
      expect(result.disposition).toBe('acknowledged');
    });
  }

  it('accepts no restarted fact before the destination restarted, and resumes a restarted page without duplicating any', async () => {
    const { sent, reads, result } = await retainedTwoPages();
    const first = failingFinish(recordingSink());
    await expect(result.consume(first)).rejects.toThrow('finish failed');
    // The restarted page arrives; the destination cannot restart.
    const sink = recordingSink({ failAt: 1 });
    const restart = sink.restart;
    let refuseRestart = true;
    sink.restart = () => {
      if (refuseRestart) {
        refuseRestart = false;
        throw new Error('destination cannot restart');
      }
      restart();
    };
    await expect(result.consume(sink, { restart: true })).rejects.toThrow('destination cannot restart');
    expect(sink.events).toEqual([]);
    expect(sink.facts).toEqual([]);
    await expect(result.consume(sink)).rejects.toMatchObject({ code: 'restart_required' });
    // Restarted again (the cursor's next sequence), then the destination
    // fails part way through the first restarted page.
    await expect(result.consume(sink, { restart: true })).rejects.toThrow('destination unavailable');
    expect(releases(sent)).toHaveLength(0);
    // Resumed without a restart: that page repeated, its accepted fact skipped.
    expect(await result.consume(sink)).toMatchObject({ how: 'acknowledged' });
    expect(readsOf(reads)).toEqual([null, position(1, 10), 'restart', 'restart', BEGIN, position(1, 10)]);
    expect(sink.events).toEqual([['restart'], ['page', '3', false], ['page', '4', true], ['finish', 2, 4]]);
    expect(sink.facts.map((fact) => `${fact.member}:${fact.kind}`)).toEqual(['state:k', 'failure:t', 'failure:t', 'payload:n']);
    expect(releases(sent)).toHaveLength(1);
  });

  it('surrenders only on explicit authority, and never replays a release whose answer was lost', async () => {
    const { worker, sent } = bearing({ pages: twoPages, release: (fields) => ({ how: fields.how, repeated: false }) });
    const channel = nativeJobChannel(worker);
    await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(1, { pollMs: 0 });
    expect(result.disposition).toBe('retained');
    expect(await result.surrender()).toMatchObject({ how: 'surrendered' });
    expect(sent.filter((r) => r.type === 'result_read')).toHaveLength(0);
    await expect(result.consume(recordingSink())).rejects.toMatchObject({ code: 'result_released' });

    const lost = bearing({ pages: twoPages, release: () => new NativeWorkerError('closed', 'connection closed') });
    const lostChannel = nativeJobChannel(lost.worker);
    await lostChannel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result: unanswered } = await lostChannel.followResult(1, { pollMs: 0 });
    const sink = recordingSink();
    await expect(unanswered.consume(sink)).rejects.toMatchObject({ code: 'closed' });
    expect(sink.events.at(-1)[0]).toBe('finish');
    expect(unanswered.disposition).toBe('uncertain');
    const releases = lost.sent.filter((r) => r.type === 'result_release').length;
    await expect(unanswered.consume(sink)).rejects.toMatchObject({ code: 'result_released' });
    expect(lost.sent.filter((r) => r.type === 'result_release')).toHaveLength(releases);
    expect(lost.sent.filter((r) => r.type === 'result_read')).toHaveLength(2);

    const pruned = bearing({
      pages: twoPages,
      release: () => new WorkerErrorResponse({ code: 'result_unknown', message: 'no longer recorded', id: 1 }),
    });
    const prunedChannel = nativeJobChannel(pruned.worker);
    await prunedChannel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result: unknown } = await prunedChannel.followResult(1, { pollMs: 0 });
    await expect(unknown.surrender()).rejects.toMatchObject({ code: 'result_unknown' });
    expect(unknown.disposition).toBe('unknown');
  });

  it('rejects an invalid page without delivering or advancing anything', async () => {
    const { worker } = bearing({
      pages: () => ({ segments: [['state', [], 'k', 'succeeded'], ['payload', [], 'n']] }),
    });
    const channel = nativeJobChannel(worker);
    await channel.admit(7, { kind: 'test_result_bearing', project: 'r' });
    const { result } = await channel.followResult(1, { pollMs: 0 });
    const sink = recordingSink();
    await expect(result.consume(sink)).rejects.toMatchObject({ code: 'result_page_invalid' });
    expect(sink.facts).toEqual([]);
    expect(result.progress).toMatchObject({ pages: 0, facts: 0 });
    expect(result.disposition).toBe('retained');
  });

  it('holds nothing for a job that bears no result', async () => {
    const { worker } = connection({
      answer: (type) => {
        if (type === 'job_submit') return { job_id: 1, state: 'queued', owner: '5' };
        if (type === 'job_status') {
          return { job_id: 1, state: 'succeeded', stop_requested: false, progress: { completed: '1', total: '1' }, result: null };
        }
        return { job_id: 1, state: 'succeeded' };
      },
    });
    const channel = nativeJobChannel(worker);
    await channel.admit(7, { kind: 'stage_file', project: 'p' });
    expect(await channel.followResult(1, { pollMs: 0, consume: (reply) => reply.state })).toEqual({ status: 'succeeded', result: null });
    expect(channel.communication()).toMatchObject({ owned: 0, retained: 0 });
  });
});
