// The thin client of Core's project scans against a scripted stand-in for the
// worker connection: what it sends, when, how it reads what Core answers, and
// that every scan's record is released however it ended. The real worker's
// scans are exercised over HTTP (tests/project-scan-http.test.js) and by
// tests/native-qualification/recovery-qualify.mjs.
import { describe, expect, it, vi } from 'vitest';
import { createScanClient } from '../src/native/scan-client.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { runWithRequestAuthority } from '../src/native/request-authority.js';
import { NativeWorkerError } from '../src/native/worker-supervisor.js';
import { WorkerErrorResponse, readProjectScan } from '../src/native/worker-protocol.js';

const OP = 'ab'.repeat(16);
const TOKEN = 'ef'.repeat(16);
const COUNTS = Object.freeze({ added: 0, updated: 0, removed: 0, held: 0, unconfirmed: 0, total: 0 });
const completed = (counts = {}, extra = {}) => ({
  state: 'succeeded', result: { project_scan: { project: 7, outcome: 'completed', ...COUNTS, ...counts, ...extra } },
});
const failed = (code, detail) => ({
  state: 'failed', failure: `the project scan failed (${code})`,
  result: { project_scan: { project: 7, outcome: 'failed', code, ...(detail === undefined ? {} : { detail }) } },
});
const reconciliation = (jobId, extra = {}) => ({
  request_job: jobId, operation_id: OP, acceptance: false, coverage: 'rmehi', project_coverage: 'incomplete', ...extra,
});

/**
 * A gated session whose scans end as \`endings\` say, one after another: an
 * ending, or a function called as the scan's execution is authorized.
 */
function session(endings, { gated = true, refuse = null } = {}) {
  const sent = [];
  const jobs = new Map();
  let exit;
  const exited = new Promise((resolve) => { exit = resolve; });
  const reply = (id, rest) => ({ job_id: id, kind: 'project_scan', project: 'project-scan:7', stop_requested: false, ...rest });
  const connection = {
    state: 'ready', jobs: true, recovery: true, gated, exited,
    async close() { sent.push(['close']); exit({ code: 0, signal: null }); return exited; },
    async jobRequest(type, fields, { consume = (value) => value } = {}) {
      sent.push([type, type === 'job_submit' ? fields.job : fields.job_id]);
      return consume(await answer(type, fields));
    },
  };
  async function answer(type, fields) {
    const scripted = refuse?.(type, fields);
    if (scripted) throw scripted;
    if (type === 'job_submit') {
      const id = jobs.size + 1;
      jobs.set(id, { ending: endings.shift(), ended: null });
      return reply(id, { state: 'queued', owner: String(900 + id) });
    }
    const job = jobs.get(fields.job_id);
    const end = async () => { job.ended ??= typeof job.ending === 'function' ? await job.ending() : job.ending; };
    if (type === 'job_proceed') {
      await end();
      return reply(fields.job_id, { state: 'running', gate: { state: 'authorized' } });
    }
    if (type === 'job_abandon') {
      job.ended = { state: 'cancelled' };
      return reply(fields.job_id, job.ended);
    }
    if (type === 'job_release') {
      job.released = (job.released ?? 0) + 1;
      return reply(fields.job_id, { state: 'succeeded' });
    }
    if (!gated) await end();
    return job.ended ? reply(fields.job_id, job.ended)
      : reply(fields.job_id, { state: 'running', gate: { state: 'waiting', token: TOKEN, received: 0 } });
  }
  return {
    connection, jobs, sent,
    submitted: () => sent.filter(([type]) => type === 'job_submit').map(([, job]) => job),
    released: () => [...jobs.values()].map(({ released = 0 }) => released),
    client: createScanClient({ connection, pollMs: 1 }),
  };
}

describe('the project scan client', () => {
  it.each([true, false])('asks Core for the scan, returns what it established and releases its record (gated: %s)', async (gated) => {
    const { client, submitted, released, connection } = session([completed({ added: 2, updated: 1, removed: 3, held: 4, unconfirmed: 5, total: 9 })], { gated });
    expect(await client.scan(7)).toEqual({ added: 2, updated: 1, removed: 3, held: 4, unconfirmed: 5, total: 9, reconciliation: null });
    expect(submitted()).toEqual([{ kind: 'project_scan', project: '7', log: 'activity' }]);
    expect(released()).toEqual([1]);
    expect(nativeJobChannel(connection)).toMatchObject({});
    expect(nativeJobChannel(connection).busy()).toBe(false);
    expect(nativeJobChannel(connection).communication().owned).toBe(0);
  });

  it('carries out the request a recovery job retained and returns Core\'s coverage unchanged', async () => {
    const { client, submitted } = session([completed({}, { reconciliation: reconciliation(41) })]);
    expect((await client.scan(7, { requestJob: 41, kind: 'diagnostic' })).reconciliation)
      .toEqual({ operationId: OP, acceptance: false, coverage: 'rmehi', projectCoverage: 'incomplete' });
    expect(submitted()).toEqual([{ kind: 'project_scan', project: '7', log: 'diagnostic', request_job: 41 }]);
  });

  it.each([true, false])('tells why Core reconciled nothing, and releases the record all the same (gated: %s)', async (gated) => {
    for (const [ending, code, detail] of [
      [failed('SCAN_CAPACITY_EXCEEDED', 'the project needs more memory than one scan may use'), 'SCAN_CAPACITY_EXCEEDED', 'the project needs more memory than one scan may use'],
      [failed('MARKER_MISMATCH'), 'MARKER_MISMATCH', null],
      [failed('IDENTITY_CHANGED'), 'IDENTITY_CHANGED', null],
      [{ state: 'cancelled' }, 'SCAN_STOPPED', null],
      [{ state: 'failed', failure: 'a step ended unexpectedly' }, 'SCAN_OUTCOME_UNKNOWN', 'a step ended unexpectedly'],
    ]) {
      const { client, released, submitted } = session([ending], { gated });
      await expect(client.scan(7)).rejects.toMatchObject({ name: 'ProjectScanError', code, detail, jobId: 1 });
      expect(released()).toEqual([1]);
      expect(submitted()).toHaveLength(1);
    }
  });

  it.each([true, false])('takes an answer outside the contract for none, and still releases the record (gated: %s)', async (gated) => {
    const { client, released, connection } = session([completed({ added: -1 })], { gated });
    await expect(client.scan(7)).rejects.toMatchObject({ code: 'malformed_message' });
    expect(released()).toEqual([1]);
    expect(nativeJobChannel(connection).busy()).toBe(false);
  });

  it('runs under the authority of the web request that asked, for its submission and its execution alone', async () => {
    const { client, released } = session([completed()]);
    const asked = [];
    const authorize = async (action, target, send) => { asked.push([action, target]); return send({ authority: 'a', authority_owner: 'o' }); };
    await runWithRequestAuthority(authorize, () => client.scan(7));
    expect(asked).toEqual([
      ['job_submit', { submission: 1, kind: 'project_scan', project: '7' }], ['job_proceed', { job: 1 }],
    ]);
    expect(released()).toEqual([1]);
  });

  it('begins nothing without authority: refused at submission, or abandoned at its gate', async () => {
    const denied = new WorkerErrorResponse({ code: 'csrf_invalid', message: 'no', id: null });
    const unsubmitted = session([]);
    await expect(runWithRequestAuthority(async () => { throw denied; }, () => unsubmitted.client.scan(7))).rejects.toBe(denied);
    expect(unsubmitted.sent).toEqual([]);

    const atGate = session([completed()]);
    const authorize = async (action, target, send) => {
      if (action === 'job_proceed') throw denied;
      return send({ authority: 'a', authority_owner: 'o' });
    };
    await expect(runWithRequestAuthority(authorize, () => atGate.client.scan(7))).rejects.toBe(denied);
    expect(atGate.sent.map(([type]) => type).filter((type) => type !== 'job_query')).toEqual(['job_submit', 'job_abandon', 'job_release']);
    expect(atGate.released()).toEqual([1]);
  });

  it('answers a session without room as busy, with nothing admitted, and a lost one as unknown', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'performance'] });
    try {
      const full = session([], { refuse: () => new WorkerErrorResponse({ code: 'capacity_reached', message: 'full', id: null }) });
      const refused = expect(full.client.scan(7)).rejects.toMatchObject({ code: 'native_busy' });
      await vi.advanceTimersByTimeAsync(3000);
      await refused;
      expect(full.jobs.size).toBe(0);
    } finally {
      vi.useRealTimers();
    }
    const lost = session([completed()], {
      refuse: (type) => (type === 'job_proceed' ? new NativeWorkerError('closed', 'the connection was closed') : null),
    });
    await expect(lost.client.scan(7)).rejects.toMatchObject({ code: 'interrupted' });
    expect(lost.sent.at(-1)).toEqual(['close']);
  });

  it('asks Core for nothing once its request ended', async () => {
    const { client, sent, connection } = session([]);
    await expect(client.scan(7, { signal: AbortSignal.abort() })).rejects.toMatchObject({ name: 'ScanInterruptedError', code: 'SCAN_INTERRUPTED' });
    expect(sent).toEqual([]);
    expect(nativeJobChannel(connection).busy()).toBe(false);
  });

  it.each([true, false])('ends no scan Core accepted with the request that asked for it (gated: %s)', async (gated) => {
    const controller = new AbortController();
    const { client, sent, submitted, released } = session([() => { controller.abort(); return completed({ added: 1, total: 1 }); }], { gated });
    expect(await client.scan(7, { signal: controller.signal })).toMatchObject({ added: 1, total: 1 });
    expect(controller.signal.aborted).toBe(true);
    expect(submitted()).toHaveLength(1);
    expect(released()).toEqual([1]);
    expect(sent.map(([type]) => type)).not.toContain('job_abandon');
  });
});

describe('what a project scan job reports', () => {
  const reply = (ending, extra = {}) => ({ kind: 'project_scan', project: 'project-scan:7', ...ending, ...extra });
  const read = (ending, requestJob = null, extra = {}) => readProjectScan(reply(ending, extra), { projectId: 7, requestJob });

  it('is a stop\'s only where nothing had been reconciled', () => {
    expect(read({ ...completed({ added: 1, total: 1 }), state: 'cancelled' })).toMatchObject({ code: null, added: 1 });
    expect(read({ state: 'cancelled' })).toEqual({ code: 'SCAN_STOPPED', detail: null });
  });

  it('accepts every coverage code and none other, and coverage exactly where it was asked for', () => {
    const told = (extra) => completed({}, { reconciliation: reconciliation(4, extra) });
    expect(read(told({ coverage: '' }), 4).reconciliation.coverage).toBe('');
    for (const [ending, requestJob] of [
      [told(), null], [completed(), 4], [told(), 5], [told({ coverage: 'rx' }), 4], [told({ coverage: ['r'] }), 4],
      [told({ project_coverage: 'most' }), 4], [told({ operation_id: 'x' }), 4], [told({ acceptance: 1 }), 4],
    ]) expect(() => read(ending, requestJob)).toThrow(/invalid project scan/);
  });

  it('refuses whatever is not the end of the scan asked for', () => {
    for (const [ending, extra] of [
      [completed(), { project: 'project-scan:8' }], [completed(), { kind: 'recovery' }], [completed({ project: 8 })],
      [{ state: 'running' }], [{ state: 'succeeded' }], [{ ...completed(), state: 'failed' }],
      [{ ...failed('IDENTITY_CHANGED'), state: 'succeeded' }], [failed('SOMETHING_ELSE')], [failed('UNBOUND', 4)],
      [completed({ total: '3' })], [completed({ held: undefined })],
    ]) expect(() => read(ending, null, extra)).toThrow();
  });
});
