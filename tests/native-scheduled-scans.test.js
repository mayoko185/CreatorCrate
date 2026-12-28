// The client of the application's own project scans against a scripted
// stand-in for the worker connection: what it sends, whose generation it
// names, how each of its scans ends and that no job outlives it. What Core
// makes of the same requests is tested in the native crate
// (protocol/authentication/tests/connected/scans.rs).
import { describe, expect, it, vi } from 'vitest';
import { createScheduledScanClient } from '../src/native/scan-client.js';
import { createStage4ScanFence } from '../src/native/stage4-scan-fence.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { runWithRequestAuthority } from '../src/native/request-authority.js';
import {
  WorkerErrorResponse, encodeRequestBody, readJobReply, readProjectScan, readScanSchedule, requestExpectation,
} from '../src/native/worker-protocol.js';

const GENERATION = 'ab'.repeat(16);
const TOKEN = 'ef'.repeat(16);
const COUNTS = Object.freeze({ added: 0, updated: 0, removed: 0, held: 0, unconfirmed: 0, total: 0 });
const completed = (counts = {}) => ({
  state: 'succeeded', result: { project_scan: { project: 7, outcome: 'completed', ...COUNTS, ...counts } },
});
const failed = (code) => ({
  state: 'failed', failure: `the project scan failed (${code})`, result: { project_scan: { project: 7, outcome: 'failed', code } },
});
const recorded = (outcome, refusal = null, failure = null) => ({
  state: outcome === 'failed' ? 'failed' : 'succeeded', ...(outcome === 'failed' ? { failure: 'x' } : {}),
  result: { scan_schedule: { outcome, refusal, failure } },
});
const SKIPPED = { project: '7', outcome: 'skipped_active' };
const RUNNING = Symbol('runs until it is ended');

/**
 * A gated session whose submissions are answered as `endings` say, one after
 * another: SKIPPED, RUNNING, an ending, or a function called as the job's
 * execution is authorized. `projects` answers the read of them, in pages.
 */
function session(endings = [], { projects = [[]], refuse = null } = {}) {
  const sent = [];
  const jobs = new Map();
  let exit;
  const exited = new Promise((resolve) => { exit = resolve; });
  const reply = (id, rest) => ({ job_id: id, ...jobs.get(id).name, stop_requested: false, ...rest });
  const connection = {
    state: 'ready', jobs: true, recovery: true, gated: true, exited,
    async close() { sent.push(['close']); exit({ code: 0, signal: null }); return exited; },
    async jobRequest(type, fields, { owner, consume = (value) => value } = {}) {
      sent.push([type, fields, owner]);
      return consume(await answer(type, fields));
    },
  };
  async function answer(type, fields) {
    const scripted = refuse?.(type, fields);
    if (scripted) throw scripted;
    if (type === 'scan_read') return { read_id: 1, state: 'pending', owner: '800' };
    if (type === 'read_query') return { read_id: 1, state: 'completed', result: { delivery: 'paged', bytes: projects.length, format: 1 } };
    if (type === 'read_page') return { next: fields.offset + 1, records: projects[fields.offset].map((id) => [175, id]) };
    if (type === 'read_release') return { read_id: 1, state: 'released' };
    if (type === 'scan_submit') {
      const ending = endings.shift();
      if (ending === SKIPPED) return SKIPPED;
      const id = jobs.size + 1;
      const name = fields.operation === 'project'
        ? { kind: 'scheduled_scan', project: `project-scan:${fields.project}` } : { kind: 'scan_schedule', project: 'scan-schedule' };
      jobs.set(id, { name, ending, ended: null, authorized: false, released: 0 });
      return reply(id, { state: 'queued', owner: String(900 + id) });
    }
    const job = jobs.get(fields.job_id);
    if (type === 'scan_proceed') {
      job.authorized = true;
      if (job.ending !== RUNNING) job.ended = typeof job.ending === 'function' ? await job.ending() : job.ending;
      return reply(fields.job_id, { state: 'running', gate: { state: 'authorized' } });
    }
    if (type === 'job_abandon') {
      job.ended ??= { state: 'cancelled' };
      return reply(fields.job_id, job.ended);
    }
    if (type === 'job_release') {
      job.released += 1;
      return reply(fields.job_id, { state: 'succeeded' });
    }
    if (job.ended) return reply(fields.job_id, job.ended);
    return reply(fields.job_id, job.authorized ? { state: 'running', gate: { state: 'authorized' } }
      : { state: 'running', gate: { state: 'waiting', token: TOKEN, received: 0 } });
  }
  const fence = createStage4ScanFence();
  return {
    connection, fence, jobs, sent,
    of: (type) => sent.filter(([sentType]) => sentType === type).map(([, fields]) => fields),
    /** Nothing it was given is kept: no record, owner, read or delivery. */
    settled() {
      const { owned, readOwners, reservations, readsInFlight } = nativeJobChannel(connection).communication();
      expect({ owned, readOwners, reservations, readsInFlight }).toEqual({ owned: 0, readOwners: 0, reservations: 0, readsInFlight: 0 });
      expect([...jobs.values()].map(({ released }) => released)).toEqual([...jobs.values()].map(() => 1));
      expect(sent.map(([type]) => type)).not.toContain('close');
    },
    client: createScheduledScanClient({ connection, generation: GENERATION, fence, pollMs: 1 }),
  };
}

describe('the application\'s own project scans', () => {
  it('reads the projects to scan of its own generation, page by page and in their order', async () => {
    const bed = session([], { projects: [[3, 1], [], [2]] });
    await expect(bed.client.listEligibleProjects()).resolves.toEqual([3, 1, 2]);
    expect(bed.of('scan_read')).toEqual([{ operation: 'eligible_projects', generation: GENERATION }]);
    expect(bed.of('read_page').map(({ offset }) => offset)).toEqual([0, 1, 2]);
    bed.settled();
  });

  it('asks for one project of one generation and nothing else, and releases its record', async () => {
    const bed = session([completed({ added: 2, total: 5 })]);
    await expect(bed.client.scanScheduledProject(7)).resolves.toEqual({
      skipped: false, added: 2, updated: 0, removed: 0, held: 0, unconfirmed: 0, total: 5, reconciliation: null,
    });
    expect(bed.of('scan_submit')).toEqual([{ submission: 1, operation: 'project', generation: GENERATION, project: '7' }]);
    expect(bed.of('scan_proceed')).toEqual([{ job_id: 1, token: TOKEN, offset: 0, proceed: true, operation: 'project', generation: GENERATION }]);
    bed.settled();
  });

  it('takes no authority from a request it runs beside, whose own work still does', async () => {
    const authorize = vi.fn();
    const bed = session([completed(), recorded('committed')], { projects: [[7]] });
    await runWithRequestAuthority(authorize, async () => {
      await bed.client.listEligibleProjects();
      await bed.client.scanScheduledProject(7);
      await bed.client.recordScheduleTiming({ lastCompletedAt: null });
    });
    expect(authorize).not.toHaveBeenCalled();
    for (const [, fields] of bed.sent) {
      expect(fields).not.toHaveProperty('authority');
      expect(fields).not.toHaveProperty('authority_owner');
    }
    bed.settled();
  });

  it('makes no job for a project that has a scan, and does not ask again', async () => {
    const bed = session([SKIPPED]);
    await expect(bed.client.scanScheduledProject(7)).resolves.toEqual({ skipped: true });
    expect(bed.of('scan_submit')).toHaveLength(1);
    expect(bed.of('job_query')).toEqual([]);
    bed.settled();
  });

  it('waits for the file actions of the project, and repeats a scan one took place beside once', async () => {
    const bed = session([() => { bed.fence.mutate(7, () => {}); return completed({ added: 1, total: 4 }); }, completed({ updated: 1, total: 4 })]);
    let end;
    void bed.fence.mutate(7, () => new Promise((resolve) => { end = resolve; }));
    const scan = bed.client.scanScheduledProject(7);
    await new Promise((resolve) => { setTimeout(resolve, 5); });
    expect(bed.sent).toEqual([]);
    end();
    await expect(scan).resolves.toMatchObject({ skipped: false, added: 1, updated: 1, total: 4 });
    expect(bed.of('scan_submit')).toHaveLength(2);
    bed.settled();
  });

  it('leaves the repetition to another scan of the project that began since', async () => {
    const disturbed = (ending) => {
      const bed = session([() => { bed.fence.mutate(7, () => {}); return ending; }, SKIPPED]);
      return bed;
    };
    const seen = disturbed(completed({ added: 1, total: 4 }));
    await expect(seen.client.scanScheduledProject(7)).resolves.toMatchObject({ skipped: false, added: 1, total: 4 });
    seen.settled();
    const moved = disturbed(failed('IDENTITY_CHANGED'));
    await expect(moved.client.scanScheduledProject(7)).resolves.toEqual({ skipped: true });
    moved.settled();
  });

  it('tells why Core reconciled nothing, and releases the record all the same', async () => {
    for (const code of ['UNBOUND', 'ARCHIVED_SCAN', 'SCAN_CAPACITY_EXCEEDED']) {
      const bed = session([failed(code)]);
      await expect(bed.client.scanScheduledProject(7)).rejects.toMatchObject({ name: 'ProjectScanError', code });
      bed.settled();
    }
  });

  it('ends a scan Core carries out as soon as it is cancelled, and returns once nothing of it is left', async () => {
    const bed = session([RUNNING]);
    const cancel = new AbortController();
    const scan = bed.client.scanScheduledProject(7, { signal: cancel.signal });
    await vi.waitFor(() => expect(bed.jobs.get(1)?.authorized).toBe(true));
    cancel.abort();
    await expect(scan).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    expect(bed.of('job_abandon')).toEqual([{ job_id: 1 }]);
    expect(bed.of('job_cancel')).toEqual([]);
    bed.settled();
  });

  it('asks for nothing once cancelled, paused, stopped or replaced', async () => {
    const aborted = AbortSignal.abort();
    const closed = [
      [session(), { signal: aborted }], [session(), {}, (fence) => fence.pauseForMaintenance()],
      [session(), {}, (fence) => fence.stop()], [session(), {}, (fence) => fence.supersede()],
    ];
    for (const [bed, options, close] of closed) {
      close?.(bed.fence);
      for (const ask of [
        () => bed.client.listEligibleProjects(options), () => bed.client.scanScheduledProject(7, options),
        () => bed.client.recordScheduleTiming({ nextScheduledAt: null, ...options }),
      ]) await expect(ask()).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
      expect(bed.sent).toEqual([]);
    }
  });

  it('ends its wait for a file action with the signal', async () => {
    const bed = session();
    const cancel = new AbortController();
    void bed.fence.mutate(7, () => new Promise(() => {}));
    const scan = bed.client.scanScheduledProject(7, { signal: cancel.signal });
    cancel.abort();
    await expect(scan).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    expect(bed.sent).toEqual([]);
  });

  it('is over, not failed, once Core serves another database, wherever Core says so', async () => {
    const refusing = (of) => (type) => (type === of ? new WorkerErrorResponse({ code: 'generation_changed', message: 'another', id: null }) : null);
    const interrupted = { code: 'SCAN_INTERRUPTED' };
    await expect(session([], { refuse: refusing('scan_read') }).client.listEligibleProjects()).rejects.toMatchObject(interrupted);
    for (const type of ['scan_submit', 'scan_proceed']) {
      const bed = session([completed(), completed()], { refuse: refusing(type) });
      await expect(bed.client.scanScheduledProject(7)).rejects.toMatchObject(interrupted);
      await expect(bed.client.recordScheduleTiming({ lastCompletedAt: null })).rejects.toMatchObject(interrupted);
      bed.settled();
    }
    const scanned = session([failed('generation_changed'), recorded('refused', 'generation_changed')]);
    await expect(scanned.client.scanScheduledProject(7)).rejects.toMatchObject(interrupted);
    await expect(scanned.client.recordScheduleTiming({ lastCompletedAt: null })).rejects.toMatchObject(interrupted);
    scanned.settled();
  });

  it('records the two times and nothing else: what is named, null for none', async () => {
    const at = '2026-01-01T01:00:00.000Z';
    const bed = session([recorded('committed'), recorded('committed'), recorded('failed', null, 'no room')]);
    await bed.client.recordScheduleTiming({ lastCompletedAt: at, nextScheduledAt: null });
    await bed.client.recordScheduleTiming({ nextScheduledAt: at });
    await expect(bed.client.recordScheduleTiming({ nextScheduledAt: at })).rejects.toThrow('failed: no room');
    expect(bed.of('scan_submit').slice(0, 2)).toEqual([
      { submission: 1, operation: 'schedule', generation: GENERATION, last_completed_at: at, next_scheduled_at: null },
      { submission: 2, operation: 'schedule', generation: GENERATION, next_scheduled_at: at },
    ]);
    bed.settled();
  });

  it('belongs to one graph: a connection, its generation and its fence', () => {
    const { connection, fence } = session();
    expect(() => createScheduledScanClient({ generation: GENERATION, fence })).toThrow('worker connection');
    expect(() => createScheduledScanClient({ connection, generation: null, fence })).toThrow('generation');
    expect(() => createScheduledScanClient({ connection, generation: GENERATION })).toThrow('fence');
  });
});

describe('what Core answers the application\'s own scans', () => {
  const asked = (fields) => requestExpectation('scan_submit', 5, { submission: 1, generation: GENERATION, ...fields });
  const project = asked({ operation: 'project', project: '7' });
  const skipped = { type: 'scan_skipped', id: 5, ...SKIPPED };

  it('is a job, or for one project alone that it has a scan', () => {
    expect(encodeRequestBody('scan_submit', { operation: 'project' }).toString()).toContain('"type":"scan_submit"');
    const job = { type: 'job', id: 5, job_id: 3, kind: 'scheduled_scan', project: 'project-scan:7', state: 'queued', stop_requested: false, progress: { completed: 0, total: 0 }, owner: '9' };
    expect(readJobReply(job, project)).toMatchObject({ job_id: 3, owner: '9' });
    expect(readJobReply(skipped, project)).toEqual(SKIPPED);
    for (const [message, request] of [
      [{ ...skipped, project: '8' }, project], [{ ...skipped, outcome: 'busy' }, project], [{ ...skipped, owner: '9' }, project],
      [{ ...skipped, job_id: 3 }, project], [{ ...skipped, id: 6 }, project],
      [skipped, asked({ operation: 'schedule' })],
      [skipped, requestExpectation('job_submit', 5, { submission: 1, operation: 'project', project: '7' })],
      [{ ...skipped, type: 'read' }, project],
    ]) expect(() => readJobReply(message, request)).toThrow();
  });

  it('is told apart from a scan a request asked for', () => {
    const reply = { kind: 'scheduled_scan', project: 'project-scan:7', ...completed({ total: 1 }) };
    expect(readProjectScan(reply, { projectId: 7, kind: 'scheduled_scan' })).toMatchObject({ code: null, total: 1 });
    expect(() => readProjectScan(reply, { projectId: 7 })).toThrow();
    expect(() => readProjectScan({ ...reply, kind: 'project_scan' }, { projectId: 7, kind: 'scheduled_scan' })).toThrow();
  });

  it('says how recording the timing ended', () => {
    expect(readScanSchedule({ kind: 'scan_schedule', ...recorded('committed') })).toEqual({ outcome: 'committed', refusal: null, failure: null });
    expect(readScanSchedule({ kind: 'scan_schedule', state: 'cancelled' })).toEqual({ outcome: 'failed', refusal: null, failure: 'cancelled' });
    for (const reply of [
      { kind: 'scheduled_scan', ...recorded('committed') }, { kind: 'scan_schedule', ...recorded('done') },
      { kind: 'scan_schedule', ...recorded('refused', 4) }, { kind: 'scan_schedule', state: 'succeeded', result: {} },
    ]) expect(() => readScanSchedule(reply)).toThrow();
  });
});
