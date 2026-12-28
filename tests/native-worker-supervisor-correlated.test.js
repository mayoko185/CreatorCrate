// The supervisor's correlated transport against a stand-in worker that
// answers each request by its id as the request itself directs (delayed,
// held, verbatim, oversized): negotiation, out-of-order completion, exact
// per-class exchange credit, protected service under ordinary saturation,
// the retirement exchange, decoding allowances with undecoded replies
// waiting in their exchange, raw result pages, refusals, and exact failure
// classification. Malformed-peer and client-only invariants only: connected
// acceptance runs against the real worker (tests/native-qualification/).
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NODE_COMMUNICATION, NativeWorkerError, startNativeWorker } from '../src/native/worker-supervisor.js';
import { pagePayload, stateOnly } from './helpers/result-pages.js';

const FIXTURE = fileURLToPath(new URL('./helpers/native-worker-fixture.js', import.meta.url));
const ROOTS = { inputRoot: '/fixture/in', workspaceRoot: '/fixture/work' };
const FAST = {
  startupTimeoutMs: 4000, requestTimeoutMs: 8000, gracefulExitTimeoutMs: 400, terminateTimeoutMs: 1000, killTimeoutMs: 1000,
};
const SESSION = '18446744073709551615';
const started = [];

async function correlated(options = {}) {
  const worker = await startNativeWorker({
    executable: process.execPath, leadingArgs: [FIXTURE, 'correlated'], qualifyJobs: ROOTS, ...FAST, ...options,
  });
  started.push(worker);
  return worker;
}

async function rejectionOf(promise) {
  try {
    await promise;
  } catch (err) {
    return err;
  }
  throw new Error('expected the promise to reject');
}

const settled = (promise) => promise.then(() => 'resolved', () => 'rejected');
const tick = (ms = 50) => new Promise((resolve) => { setTimeout(resolve, ms); });

afterEach(async () => {
  for (const worker of started.splice(0)) await worker.close().catch(() => {});
});

describe('correlated native worker transport', () => {
  it('negotiates correlated exchanges with the exact limits and the session identity', async () => {
    const worker = await correlated();
    expect(worker.correlated).toBe(true);
    expect(worker.session).toBe(SESSION);
    expect(worker.identity).toMatchObject({
      capabilities: ['jobs', 'correlated'], exchanges: { ordinary: 8, bulk: 8, control: 8, retirement: 1 }, session: SESSION,
    });
  });

  it('completes independent exchanges out of order, each with its own reply', async () => {
    const worker = await correlated();
    const order = [];
    const slow = worker.jobRequest('job_query', { job_id: 1, delay_ms: 300 }).then((reply) => { order.push(['slow', reply.job_id]); });
    const fast = worker.jobRequest('job_query', { job_id: 2 }).then((reply) => { order.push(['fast', reply.job_id]); });
    await Promise.all([slow, fast]);
    expect(order).toEqual([['fast', 2], ['slow', 1]]);
  });

  it('holds exactly the exchanges of each class, serves owned control and status under ordinary saturation, and keeps retirement apart', async () => {
    const worker = await correlated();
    const ordinary = Array.from({ length: 20 }, (_, i) => worker.jobRequest('job_query', { job_id: 10 + i, hold: true }));
    const control = Array.from({ length: 10 }, (_, i) => worker.jobRequest('job_cancel', { job_id: 40 + i, hold: true }, { owner: String(40 + i) }));
    await tick();
    expect(worker.communication()).toMatchObject({
      held: { ordinary: 8, bulk: 0, control: 8, retirement: 0 }, waiting: { query: 12, control: 2 },
    });
    // Protected bulk for accepted work progresses while ordinary and control are full.
    expect(await worker.jobRequest('job_status', {
      job_id: 5,
      reply: '{"type":"job_status","id":$ID,"job_id":5,"kind":"k","project":"p","state":"running","stop_requested":false,"progress":{"completed":"0","total":"18446744073709551615"},"result":null}',
    }, { owner: '5' })).toMatchObject({ state: 'running', progress: { total: '18446744073709551615' } });
    // The retirement exchange is never behind any of them.
    expect(await worker.jobRequest('engine_shutdown', { budget_ms: 1000 })).toMatchObject({ admission: 'stopping' });
    // Each release lets the requests that waited in, which hold again.
    const all = Promise.all([...ordinary, ...control]);
    let done = false;
    all.then(() => { done = true; });
    for (let round = 0; round < 10 && !done; round += 1) {
      expect(await worker.jobRequest('job_query', { job_id: 6, release: true }, { owner: '6' })).toMatchObject({ job_id: 6 });
      await tick();
    }
    await all;
    const peaks = worker.communication().peaks;
    expect(peaks).toMatchObject({ ordinary: 8, control: 8, bulk: 1, retirement: 1 });
    expect((await worker.jobRequest('engine_query')).max_outstanding).toBeLessThanOrEqual(25);
  });

  it('counts the owner\'s opening of a scheduled scan\'s gate as control, and holds a ninth control exchange back', async () => {
    const worker = await correlated();
    const proceed = { job_id: 50, token: 'ab'.repeat(16), offset: 0, proceed: true, operation: 'project', generation: 'cd'.repeat(16) };
    const authorized = '{"type":"job","id":$ID,"job_id":50,"kind":"scheduled_scan","project":"project-scan:7","state":"running",'
      + '"stop_requested":false,"progress":{"completed":0,"total":1},"gate":{"state":"authorized"}}';
    let decoded;
    await worker.jobRequest('scan_proceed', { ...proceed, reply: authorized }, {
      owner: '50', consume: () => { decoded = worker.communication().decoded; },
    });
    expect(decoded.protected).toBeGreaterThan(0);
    expect(decoded.ordinary).toBe(0);
    expect(worker.communication().peaks).toMatchObject({ control: 1, ordinary: 0 });

    const control = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_cancel', { job_id: 40 + i, hold: true }, { owner: String(40 + i) }));
    const ninth = worker.jobRequest('scan_proceed', { ...proceed, reply: authorized }, { owner: '50' });
    await tick();
    expect(worker.communication()).toMatchObject({ held: { ordinary: 0, control: 8 }, waiting: { control: 1, query: 0 } });
    await worker.jobRequest('job_query', { job_id: 6, release: true }, { owner: '6' });
    expect(await ninth).toMatchObject({ job_id: 50, gate: { state: 'authorized' } });
    expect(await Promise.all(control)).toHaveLength(8);
    expect(worker.communication().peaks).toMatchObject({ control: 8, ordinary: 0 });

    // Without the owner it is ordinary, as the worker counts it.
    await worker.jobRequest('scan_proceed', { ...proceed, reply: authorized });
    expect(worker.communication().peaks).toMatchObject({ ordinary: 1 });
  });

  it('writes the requests of one job in the order they were made, whatever class each is of', async () => {
    const written = [];
    const worker = await correlated({
      hooks: {
        spawned(child) {
          const write = child.stdin.write.bind(child.stdin);
          child.stdin.write = (frame, ...rest) => {
            const { type, job_id: jobId } = JSON.parse(frame.subarray(4).toString('utf8'));
            written.push([type, jobId]);
            return write(frame, ...rest);
          };
        },
      },
    });
    const of = (jobId) => written.filter(([, id]) => id === jobId).map(([type]) => type);
    const reply = (jobId, gate) => `{"type":"job","id":$ID,"job_id":${jobId},"kind":"k","project":"p","state":"running",`
      + `"stop_requested":false,"progress":{"completed":0,"total":1},"gate":{"state":"${gate}"}}`;
    // What each asks beside its job, and the gate its reply must then report.
    const SHAPES = { job_registration: [{}, 'attempted'], job_report: [{ outcome: 'completed' }, 'reported'] };
    const request = (type, jobId, { owned = true } = {}) => {
      const [fields, gate] = SHAPES[type] ?? [type.endsWith('_proceed') ? { proceed: true } : {}, 'authorized'];
      return worker.jobRequest(type, { job_id: jobId, ...fields, reply: reply(jobId, gate) }, { owner: owned ? String(jobId) : undefined });
    };

    // The writer is busy with the first request while the others are made.
    let jobId = 100;
    for (const proceed of ['job_proceed', 'notification_proceed', 'scan_proceed']) {
      for (const owned of [true, false]) {
        jobId += 1;
        const busy = worker.jobRequest('engine_query');
        expect(worker.communication().writing).toBe(true);
        await Promise.all([busy, request(proceed, jobId, { owned }), request('job_abandon', jobId)]);
        expect(of(jobId)).toEqual([proceed, 'job_abandon']);
      }
    }

    // With no control exchange free, what follows a waiting request waits too.
    const control = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_cancel', { job_id: 40 + i, hold: true }, { owner: String(40 + i) }));
    const types = ['job_proceed', 'notification_proceed', 'scan_proceed', 'job_cancel', 'job_abandon', 'job_registration', 'job_report'];
    const waiting = types.flatMap((type, i) => [request(type, 200 + i), request('job_release', 200 + i)]);
    await tick();
    expect(types.map((_, i) => of(200 + i))).toEqual(types.map(() => []));
    await worker.jobRequest('job_query', { job_id: 6, release: true }, { owner: '6' });
    await Promise.all([...control, ...waiting]);
    expect(types.map((_, i) => of(200 + i))).toEqual(types.map((type) => [type, 'job_release']));
  });

  it('charges decoded replies until their consumer has finished, and leaves a reply that does not fit undecoded in its exchange alone', async () => {
    const worker = await correlated();
    const BIG = 60_000;
    const releases = [];
    const holding = () => new Promise((resolve) => { releases.push(resolve); });
    const owned = Array.from({ length: 20 }, (_, i) => worker.jobRequest('job_query', { job_id: 100 + i, big: BIG }, {
      owner: String(100 + i), consume: holding,
    }));
    await tick(300);
    const state = worker.communication();
    const charge = NODE_COMMUNICATION.decodedCharge;
    const fits = Math.floor(NODE_COMMUNICATION.protectedDecoded / (charge * 60_150));
    expect(releases.length).toBeGreaterThanOrEqual(fits - 1);
    expect(releases.length).toBeLessThan(20);
    expect(state.decoded.protected).toBeLessThanOrEqual(NODE_COMMUNICATION.protectedDecoded);
    expect(state.parked.protected).toBe(20 - releases.length);
    // Each undecoded reply keeps only its own exchange.
    expect(state.held.bulk).toBe(state.parked.protected);
    // The ordinary allowance and exchanges are untouched.
    expect(await worker.jobRequest('job_query', { job_id: 1 })).toMatchObject({ job_id: 1 });
    for (const release of releases.splice(0)) release();
    await tick(100);
    for (const release of releases.splice(0)) release();
    expect(await Promise.all(owned)).toHaveLength(20);
    expect(worker.communication()).toMatchObject({ decoded: { ordinary: 0, protected: 0 }, parked: { protected: 0 } });
  });

  it('hands a result page over as its counted frame, held until its consumer has finished', async () => {
    const worker = await correlated();
    const payload = pagePayload({ id: '$ID', jobId: 1, session: '$SID', segments: stateOnly() }).toString('utf8');
    let release;
    let seen;
    const page = worker.jobRequest('result_read', { job_id: 1, reply: payload }, {
      owner: '9', raw: true, consume: (raw) => { seen = raw; return new Promise((resolve) => { release = resolve; }); },
    });
    await tick();
    expect(Buffer.isBuffer(seen.payload)).toBe(true);
    expect(seen.payload.toString('utf8')).toContain(`"id":${seen.id},"job_id":1`);
    expect(worker.communication()).toMatchObject({ pagesHeld: 1, held: { bulk: 0 }, decoded: { protected: 0 } });
    release('consumed');
    expect(await page).toBe('consumed');
    expect(worker.communication().pagesHeld).toBe(0);
    // A refusal of a page is an ordinary error reply.
    const refused = await rejectionOf(worker.jobRequest('result_read', {
      job_id: 1, reply: '{"type":"error","id":$ID,"code":"cursor_mismatch","message":"m"}',
    }, { owner: '9', raw: true, consume: () => 'never' }));
    expect(refused).toBeInstanceOf(WorkerErrorResponse);
    expect(refused.code).toBe('cursor_mismatch');
  });

  it('settles a request the worker refused unbuilt for want of an exchange as refused, keeping the session', async () => {
    const worker = await correlated();
    const refused = await rejectionOf(worker.jobRequest('job_submit', {
      submission: 1, job: { kind: 'k', project: 'p' },
      reply: '{"type":"error","id":null,"exchange":$ID,"code":"exchange_capacity","message":"full"}',
    }));
    expect(refused).toBeInstanceOf(WorkerErrorResponse);
    expect(refused).toMatchObject({ code: 'exchange_capacity', refused: true });
    expect(worker.state).toBe('ready');
    expect(worker.communication().held.ordinary).toBe(0);
  });

  it('settles every request exactly once when the worker ends the session: never sent, or possibly received', async () => {
    const worker = await correlated();
    const sent = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_submit', {
      submission: i + 1, job: { kind: 'k', project: 'p' }, hold: true,
    }));
    const waiting = Array.from({ length: 3 }, (_, i) => worker.jobRequest('job_submit', {
      submission: 20 + i, job: { kind: 'k', project: 'p' },
    }));
    await tick();
    const ending = await rejectionOf(worker.jobRequest('job_query', {
      job_id: 1, reply: '{"type":"error","id":null,"code":"exchange_limit","message":"the peer exceeded"}',
    }, { owner: '1' }));
    expect(ending).toBeInstanceOf(NativeWorkerError);
    expect(ending.code).toBe('worker_error');
    const sentErrors = await Promise.all(sent.map(rejectionOf));
    const waitingErrors = await Promise.all(waiting.map(rejectionOf));
    expect(sentErrors.every((err) => err === ending && err.sent !== false)).toBe(true);
    expect(waitingErrors.every((err) => err.code === 'not_sent' && err.sent === false)).toBe(true);
    expect(worker.state).toBe('failed');
  });

  it('ends the connection on a reply to no outstanding exchange, a duplicate envelope member or an oversized frame', async () => {
    for (const reply of [
      '{"type":"pong","id":999999}',
      '{"type":"job","id":$ID,"id":$ID}',
      '{"type":"job","id":"$ID"}',
    ]) {
      const worker = await correlated();
      const held = worker.jobRequest('job_query', { job_id: 3, hold: true });
      const err = await rejectionOf(worker.jobRequest('job_query', { job_id: 4, reply }));
      expect(err).toBeInstanceOf(NativeWorkerError);
      expect(err.code).toBe('protocol_error');
      expect(await rejectionOf(held)).toBe(err);
      expect(worker.state).toBe('failed');
    }
  });

  it('fences new work at once, refusing what waits as never sent, while accepted work keeps its control', async () => {
    const worker = await correlated();
    const occupying = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_query', { job_id: i + 1, hold: true }));
    await tick();
    expect(worker.communication().held.ordinary).toBe(8);
    const waiting = worker.jobRequest('job_submit', { submission: 1, job: { kind: 'k', project: 'p' } });
    await tick();
    worker.fence();
    const refused = await rejectionOf(waiting);
    expect(refused).toMatchObject({ code: 'fenced', sent: false });
    expect(await rejectionOf(worker.jobRequest('job_submit', { submission: 2, job: { kind: 'k', project: 'p' } })))
      .toMatchObject({ code: 'fenced', sent: false });
    expect(await worker.jobRequest('job_cancel', { job_id: 9, release: true }, { owner: '9' })).toMatchObject({ job_id: 9 });
    expect(await Promise.all(occupying)).toHaveLength(8);
    expect(await settled(worker.jobRequest('engine_shutdown', { budget_ms: 10 }))).toBe('resolved');
  });

  it('bounds new work waiting to its frames, refusing the next as busy before anything is written', async () => {
    const worker = await correlated();
    const occupying = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_query', { job_id: i + 1, hold: true }));
    await tick();
    const fields = (n) => ({ submission: n, job: { kind: 'k', project: 'p' } });
    const queued = Array.from({ length: NODE_COMMUNICATION.newWorkWaiting }, (_, i) => worker.jobRequest('job_submit', fields(i + 1)));
    expect(worker.communication().newWaiting).toBe(264);
    expect(await rejectionOf(worker.jobRequest('job_submit', fields(999)))).toMatchObject({ code: 'busy', sent: false });
    await worker.jobRequest('job_query', { job_id: 99, release: true }, { owner: '99' });
    expect(await Promise.all([...occupying, ...queued])).toHaveLength(272);
    expect(worker.communication()).toMatchObject({ newWaiting: 0, callerCharged: 0, peaks: { newWaiting: 264 } });
  });

  it('consults new work only as it is about to be written, refusing it unsent with the error returned and freeing its place', async () => {
    const worker = await correlated();
    const occupying = Array.from({ length: 8 }, (_, i) => worker.jobRequest('job_query', { job_id: i + 1, hold: true }));
    await tick();
    const fields = (n) => ({ submission: n, job: { kind: 'k', project: 'p' } });
    const consulted = [];
    const refusal = Object.assign(new Error('every delivery owner is held'), { code: 'delivery_capacity' });
    const refused = rejectionOf(worker.jobRequest('job_submit', fields(1), { beforeWrite: () => { consulted.push(1); return refusal; } }));
    const written = worker.jobRequest('job_submit', fields(2), { beforeWrite: () => { consulted.push(2); return null; } });
    await tick();
    // Still waiting for an exchange: neither is consulted, both hold their place.
    expect(consulted).toEqual([]);
    expect(worker.communication().newWaiting).toBe(2);
    await worker.jobRequest('job_query', { job_id: 99, release: true }, { owner: '99' });
    const err = await refused;
    expect(err).toBe(refusal);
    expect(err.sent).toBe(false);
    expect(await settled(written)).toBe('resolved');
    expect(consulted).toEqual([1, 2]);
    expect(await Promise.all(occupying)).toHaveLength(8);
    expect(worker.communication()).toMatchObject({ newWaiting: 0, callerCharged: 0 });
    // Only new work takes one.
    expect(await rejectionOf(worker.jobRequest('job_query', { job_id: 1 }, { beforeWrite: () => null })))
      .toMatchObject({ code: 'invalid_request', sent: false });
  });
});
