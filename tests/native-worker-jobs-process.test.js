// The Rust job engine and its private staging workload through the real
// worker's job-qualification composition, driven by the supervisor. Gated like
// tests/native-worker-protocol-process.test.js: CREATORCRATE_NATIVE_WORKER
// names a Linux worker built from native/, and CREATORCRATE_NATIVE_QUALIFICATION
// makes a missing worker fail the suite instead of skipping it.
//
// The test only creates disposable fixtures, submits, queries and cancels, and
// inspects the disposable roots afterwards. Every job state, all progress and
// every filesystem effect inside the workspace root come from the worker.
// Fixtures live under os.tmpdir(); qualification runs point TMPDIR at a
// container-local tmpfs.
import { execFileSync } from 'node:child_process';
import { randomFillSync } from 'node:crypto';
import {
  chmodSync, closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, renameSync, rmSync,
  symlinkSync, writeFileSync, writeSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { afterEach, describe, expect, it } from 'vitest';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NativeWorkerError, startNativeWorker } from '../src/native/worker-supervisor.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
const FAST = { gracefulExitTimeoutMs: 20_000, terminateTimeoutMs: 1000, killTimeoutMs: 2000 };
const MIB = 1024 * 1024;
// The representative workload: slightly above the observed 509,519,333-byte archive.
const LARGE_BYTES = 512 * MIB;
// Accepted WP 2.1 synthetic control threshold, kept for real filesystem work.
const CONTROL_THRESHOLD_MS = 500;
const LONG = 180_000;

function assertLinuxWorker() {
  if (!WORKER) {
    throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  }
  const buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  if (!/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux creatorcrate-native-worker:\n${buildInfo}`);
  }
  if (process.getuid() === 0) {
    throw new Error('run the native jobs process suite as an unprivileged user; root bypasses the permission cases');
  }
}

async function rejectionOf(promise) {
  try {
    await promise;
  } catch (err) {
    return err;
  }
  throw new Error('expected the promise to reject');
}

function stageJob(project, input, verify = false) {
  return { kind: 'stage_file', project, input, verify };
}

// Disposable sibling roots: `in` for inputs, `work` for the worker's workspaces.
const created = [];
function makeRoots() {
  const base = mkdtempSync(path.join(tmpdir(), 'creatorcrate-staging-test-'));
  const roots = { base, inputRoot: path.join(base, 'in'), workspaceRoot: path.join(base, 'work') };
  mkdirSync(roots.inputRoot);
  mkdirSync(roots.workspaceRoot);
  created.push(roots);
  return roots;
}

// Random 1 MiB blocks: content the copy cannot reproduce from a pattern.
function writeFixture(file, bytes) {
  const fd = openSync(file, 'wx');
  try {
    const block = Buffer.allocUnsafe(MIB);
    for (let written = 0; written < bytes;) {
      const length = Math.min(MIB, bytes - written);
      randomFillSync(block, 0, length);
      writeSync(fd, block, 0, length);
      written += length;
    }
  } finally {
    closeSync(fd);
  }
}

function workspaces(roots) {
  return readdirSync(roots.workspaceRoot).filter((name) => name.startsWith('creatorcrate-stage-'));
}

// Peak resident memory of a live worker, from Linux procfs.
function peakResidentKiB(pid) {
  const line = readFileSync(`/proc/${pid}/status`, 'utf8').split('\n').find((l) => l.startsWith('VmHWM:'));
  return Number.parseInt(line.slice('VmHWM:'.length), 10);
}

afterEach(() => {
  for (const roots of created.splice(0)) {
    chmodSync(roots.workspaceRoot, 0o700);
    rmSync(roots.base, { recursive: true, force: true });
  }
});

describe.skipIf(!RUN_WORKER_TESTS)('native job engine and private staging through the compiled worker', () => {
  if (RUN_WORKER_TESTS) assertLinuxWorker();
  const start = (roots, options = {}) => startNativeWorker({
    executable: WORKER, ...FAST, qualifyJobs: { inputRoot: roots.inputRoot, workspaceRoot: roots.workspaceRoot }, ...options,
  });

  async function waitFor(worker, jobId, predicate, what, timeoutMs = 60_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const job = await worker.jobRequest('job_query', { job_id: jobId });
      if (predicate(job)) return job;
      if (Date.now() > deadline) throw new Error(`job ${jobId} never became ${what}: ${JSON.stringify(job)}`);
      await delay(2);
    }
  }

  const terminal = (job) => ['succeeded', 'failed', 'cancelled'].includes(job.state);

  async function waitSettled(worker) {
    const deadline = Date.now() + 60_000;
    for (;;) {
      const engine = await worker.jobRequest('engine_query');
      if (engine.settled) return engine;
      if (Date.now() > deadline) throw new Error(`engine never settled: ${JSON.stringify(engine)}`);
      await delay(5);
    }
  }

  // Times one control request; records the round trip.
  function timer() {
    const roundTrips = [];
    const timed = async (call) => {
      const started = performance.now();
      try {
        return await call();
      } finally {
        roundTrips.push(performance.now() - started);
      }
    };
    return { roundTrips, timed, max: () => Math.max(...roundTrips) };
  }

  it('grants no job capability to an ordinary protocol session', async () => {
    const worker = await startNativeWorker({ executable: WORKER, ...FAST });
    expect(worker.jobs).toBe(false);
    const err = await rejectionOf(worker.jobRequest('engine_query'));
    expect(err).toBeInstanceOf(NativeWorkerError);
    expect(err.code).toBe('capability_unavailable');
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  });

  it('refuses to start the job composition without separate existing roots', async () => {
    const roots = makeRoots();
    for (const qualifyJobs of [
      { inputRoot: path.join(roots.base, 'missing'), workspaceRoot: roots.workspaceRoot },
      { inputRoot: roots.base, workspaceRoot: roots.workspaceRoot },
    ]) {
      const err = await rejectionOf(startNativeWorker({ executable: WORKER, ...FAST, qualifyJobs }));
      expect(err).toBeInstanceOf(NativeWorkerError);
      expect(err.exit).toMatchObject({ code: 1 });
      expect(err.diagnostics.stderr).toContain('cannot open the staging roots');
    }
  });

  it('stages contained regular files and reports ordinary input failures', async () => {
    const roots = makeRoots();
    const small = Buffer.from('contained staging input\n');
    mkdirSync(path.join(roots.inputRoot, 'nested'));
    writeFileSync(path.join(roots.inputRoot, 'nested', 'small.txt'), small);
    writeFileSync(path.join(roots.inputRoot, 'empty.bin'), '');
    writeFixture(path.join(roots.inputRoot, 'odd.bin'), 3 * MIB + 12_345);
    writeFileSync(path.join(roots.base, 'secret.txt'), 'outside');
    symlinkSync('../secret.txt', path.join(roots.inputRoot, 'escape-link'));
    symlinkSync('nested/small.txt', path.join(roots.inputRoot, 'inner-link'));
    execFileSync('mkfifo', [path.join(roots.inputRoot, 'fifo')]);
    writeFileSync(path.join(roots.workspaceRoot, 'unrelated.txt'), 'keep');
    const worker = await start(roots);
    expect(worker.identity.capabilities).toEqual(['jobs']);

    const cases = [
      ['nested/small.txt', true, 'succeeded'],
      ['empty.bin', true, 'succeeded'],
      ['odd.bin', true, 'succeeded'],
      ['inner-link', false, 'succeeded'],
      ['escape-link', false, /open input escape-link: leads outside its authorized root/],
      ['missing.bin', false, /open input missing\.bin: not found/],
      ['nested', false, /open input nested: not a regular file/],
      // A FIFO without a writer would trap an ordinary open; it is refused at once.
      ['fifo', false, /open input fifo: not a regular file/],
    ];
    let submission = 0;
    const results = [];
    for (const [input, verify] of cases) {
      submission += 1;
      const admitted = await worker.jobRequest('job_submit', { submission, job: stageJob(`p${submission}`, input, verify) });
      expect(admitted).toMatchObject({ kind: 'stage_file', state: 'queued', progress: { completed: 0, total: 0 } });
      results.push(await waitFor(worker, admitted.job_id, terminal, 'terminal'));
    }
    cases.forEach(([input, , expected], n) => {
      const job = results[n];
      if (typeof expected === 'string') {
        expect(job.state, `${input}: ${job.failure}`).toBe(expected);
      } else {
        expect(job.state, input).toBe('failed');
        expect(job.failure).toMatch(expected);
      }
    });
    // Verified jobs count each byte twice: once staged, once compared.
    expect(results[0].progress).toEqual({ completed: 2 * small.length, total: 2 * small.length });
    expect(results[1].progress).toEqual({ completed: 0, total: 0 });
    expect(results[2].progress.completed).toBe(2 * (3 * MIB + 12_345));
    expect(results[3].progress).toEqual({ completed: small.length, total: small.length });

    // Request-level path authority: rejected before admission.
    for (const input of ['/etc/passwd', '../work/x', 'a/../../secret.txt', '', 'a\\b']) {
      submission += 1;
      const err = await rejectionOf(worker.jobRequest('job_submit', { submission, job: stageJob('p', input) }));
      expect(err).toBeInstanceOf(WorkerErrorResponse);
      expect(err.code, input).toBe('malformed_message');
    }
    submission += 1;
    const retired = await rejectionOf(worker.jobRequest('job_submit', {
      submission, job: { kind: 'qualification_steps', project: 'p', steps: 1, step_ms: 0 },
    }));
    expect(retired.code).toBe('unsupported_job');

    expect(workspaces(roots)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual(['unrelated.txt']);
    expect(readFileSync(path.join(roots.base, 'secret.txt'), 'utf8')).toBe('outside');
    expect(readFileSync(path.join(roots.inputRoot, 'nested', 'small.txt'))).toEqual(small);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  });

  it('streams the representative large input with progress, bounded memory and responsive control', async () => {
    const roots = makeRoots();
    writeFixture(path.join(roots.inputRoot, 'large.bin'), LARGE_BYTES);
    const worker = await start(roots);
    const before = peakResidentKiB(worker.pid);
    const started = performance.now();
    const { job_id: jobId } = await worker.jobRequest('job_submit', { submission: 1, job: stageJob('a', 'large.bin', true) });

    const { roundTrips, timed, max } = timer();
    const samples = [];
    let sawWorkspace = false;
    let job;
    for (;;) {
      job = await timed(() => worker.jobRequest('job_query', { job_id: jobId }));
      samples.push(job.progress.completed);
      if (terminal(job)) break;
      await timed(() => worker.ping('during staging'));
      await timed(() => worker.jobRequest('engine_query'));
      // A running job opens its input before its workspace exists and removes
      // the workspace before it settles, so the workspace is seen only between.
      const present = workspaces(roots).length;
      expect(present).toBeLessThanOrEqual(1);
      sawWorkspace ||= present === 1;
    }
    expect(sawWorkspace).toBe(true);
    const elapsedMs = performance.now() - started;
    const after = peakResidentKiB(worker.pid);
    expect(job.state, job.failure).toBe('succeeded');
    expect(job.progress).toEqual({ completed: 2 * LARGE_BYTES, total: 2 * LARGE_BYTES });
    for (let i = 1; i < samples.length; i += 1) expect(samples[i]).toBeGreaterThanOrEqual(samples[i - 1]);
    const distinct = new Set(samples.filter((n) => n > 0 && n < 2 * LARGE_BYTES)).size;
    expect(distinct).toBeGreaterThan(3);
    expect(workspaces(roots)).toEqual([]);
    expect(max()).toBeLessThan(CONTROL_THRESHOLD_MS);
    // Two 1 MiB buffers per job; the 512 MiB payload is never held in memory.
    expect(after).toBeLessThan(64 * 1024);
    console.log(`[large staging] ${LARGE_BYTES} bytes staged and compared in ${elapsedMs.toFixed(0)} ms; `
      + `${distinct} intermediate progress values; ${roundTrips.length} control round trips, max ${max().toFixed(1)} ms; `
      + `worker VmHWM ${before} KiB before, ${after} KiB after`);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('schedules, cancels, drains and shuts down real staging jobs while control stays responsive', async () => {
    const roots = makeRoots();
    writeFixture(path.join(roots.inputRoot, 'large.bin'), LARGE_BYTES);
    writeFileSync(path.join(roots.inputRoot, 'small.txt'), 'small');
    const worker = await start(roots);
    const { roundTrips, timed, max } = timer();
    const submit = (submission, job) => timed(() => worker.jobRequest('job_submit', { submission, job }));

    const a1 = await submit(1, stageJob('a', 'large.bin', true));
    const b1 = await submit(2, stageJob('b', 'large.bin', true));
    const a2 = await submit(3, stageJob('a', 'small.txt'));
    expect([a1.job_id, b1.job_id, a2.job_id]).toEqual([1, 2, 3]);
    await waitFor(worker, 1, (job) => job.state === 'running' && job.progress.completed > 0, 'running with progress');
    await waitFor(worker, 2, (job) => job.state === 'running', 'running');

    // Both execution slots hold real staging work; every control path answers.
    expect(await timed(() => worker.ping('busy'))).toMatchObject({ payload: 'busy' });
    expect(await timed(() => worker.jobRequest('engine_query'))).toMatchObject({ admission: 'open', running: 2, queued: 1 });
    // Project a holds its grant, so its second job waits behind the first.
    expect((await timed(() => worker.jobRequest('job_query', { job_id: 3 }))).state).toBe('queued');
    for (let n = 0; n < 15; n += 1) await submit(10 + n, stageJob(`q${n}`, 'small.txt'));
    const full = await rejectionOf(submit(30, stageJob('r', 'small.txt')));
    expect(full.code).toBe('capacity_reached');
    // The rejected 30 was not consumed; the last admitted number was 24.
    for (const submission of [24, 3]) {
      const duplicate = await rejectionOf(submit(submission, stageJob('c', 'small.txt')));
      expect(duplicate.code).toBe('duplicate_submission');
    }
    const queuedIds = [];
    for (let id = 4; id <= 18; id += 1) queuedIds.push(id);
    for (const id of queuedIds) {
      expect((await timed(() => worker.jobRequest('job_cancel', { job_id: id }))).state).toBe('cancelled');
    }

    // A running stop is only requested; the job keeps its grants until it returns.
    const stopping = await timed(() => worker.jobRequest('job_cancel', { job_id: 1 }));
    expect(stopping).toMatchObject({ state: 'running', stop_requested: true });
    const cancelled = await waitFor(worker, 1, terminal, 'terminal');
    expect(cancelled.state).toBe('cancelled');
    expect(cancelled.progress.completed).toBeLessThan(cancelled.progress.total);
    expect((await timed(() => worker.jobRequest('job_cancel', { job_id: 1 }))).state).toBe('cancelled');
    // a2 ran only after a1 settled and released project a.
    expect((await waitFor(worker, 3, terminal, 'terminal')).state).toBe('succeeded');

    expect((await timed(() => worker.jobRequest('engine_drain'))).admission).toBe('draining');
    const closed = await rejectionOf(submit(40, stageJob('d', 'small.txt')));
    expect(closed.code).toBe('admission_closed');
    const shutdown = await timed(() => worker.jobRequest('engine_shutdown'));
    expect(shutdown).toMatchObject({ admission: 'stopping', queued: 0 });
    expect(await waitSettled(worker)).toMatchObject({ admission: 'stopping', running: 0, queued: 0 });
    expect(['succeeded', 'cancelled']).toContain((await worker.jobRequest('job_query', { job_id: 2 })).state);
    expect(workspaces(roots)).toEqual([]);
    expect(max()).toBeLessThan(CONTROL_THRESHOLD_MS);
    console.log(`[busy control] ${roundTrips.length} control round trips while staging ran, max ${max().toFixed(1)} ms`);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('reports a cleanup failure as failed even after a stop and refuses further workspaces', async () => {
    const roots = makeRoots();
    writeFixture(path.join(roots.inputRoot, 'large.bin'), LARGE_BYTES);
    writeFileSync(path.join(roots.inputRoot, 'small.txt'), 'small');
    const worker = await start(roots);
    await worker.jobRequest('job_submit', { submission: 1, job: stageJob('a', 'large.bin', true) });
    await waitFor(worker, 1, (job) => job.state === 'running' && workspaces(roots).length === 1, 'running in a workspace');
    const [residue] = workspaces(roots);
    // A read-only workspace root denies removing the workspace's own entry.
    chmodSync(roots.workspaceRoot, 0o500);
    expect((await worker.jobRequest('job_cancel', { job_id: 1 })).stop_requested).toBe(true);
    const failed = await waitFor(worker, 1, terminal, 'terminal');
    chmodSync(roots.workspaceRoot, 0o700);
    expect(failed.state).toBe('failed');
    expect(failed.failure).toMatch(/^staging ended, but cleanup failed: remove workspace /);
    expect(failed.failure).toContain(path.join(roots.workspaceRoot, residue));
    expect(workspaces(roots)).toEqual([residue]);

    await worker.jobRequest('job_submit', { submission: 2, job: stageJob('a', 'small.txt') });
    const refused = await waitFor(worker, 2, terminal, 'terminal');
    expect(refused.state).toBe('failed');
    expect(refused.failure).toContain('refuses new workspaces');
    expect(workspaces(roots)).toEqual([residue]);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('never removes a replacement for a workspace moved away while staging runs', async () => {
    const roots = makeRoots();
    writeFixture(path.join(roots.inputRoot, 'large.bin'), LARGE_BYTES);
    writeFileSync(path.join(roots.inputRoot, 'small.txt'), 'small');
    const worker = await start(roots);
    await worker.jobRequest('job_submit', { submission: 1, job: stageJob('a', 'large.bin', true) });
    await waitFor(worker, 1, (job) => job.state === 'running' && workspaces(roots).length === 1, 'running in a workspace');
    const original = path.join(roots.workspaceRoot, workspaces(roots)[0]);
    const moved = path.join(roots.workspaceRoot, 'moved');
    renameSync(original, moved);
    mkdirSync(original);
    writeFileSync(path.join(original, 'foreign.txt'), 'foreign');
    const settled = await waitFor(worker, 1, terminal, 'terminal');
    const probe = {
      state: settled.state,
      foreignPreserved: existsSync(path.join(original, 'foreign.txt'))
        && readFileSync(path.join(original, 'foreign.txt'), 'utf8') === 'foreign',
      movedOwnedPresent: existsSync(moved),
    };
    console.log(`[displaced workspace] ${JSON.stringify(probe)} ${settled.failure ?? ''}`);
    expect(probe).toEqual({ state: 'failed', foreignPreserved: true, movedOwnedPresent: true });
    expect(settled.failure).toMatch(/^staging ended, but cleanup failed: /);
    expect(settled.failure).toContain('unknown');

    await worker.jobRequest('job_submit', { submission: 2, job: stageJob('a', 'small.txt') });
    const refused = await waitFor(worker, 2, terminal, 'terminal');
    expect(refused.failure).toContain('refuses new workspaces');
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('passes the explicit staging qualification entry point and removes its run directory', async () => {
    const roots = makeRoots();
    const entry = new URL('../src/native/qualify-worker.js', import.meta.url);
    const stdout = execFileSync(process.execPath, [
      entry.pathname, '--worker', WORKER, '--staging', roots.base, '--bytes', String(8 * MIB + 3),
    ], { encoding: 'utf8' });
    expect(stdout).toMatch(/job 1: succeeded; progress 16777222\/16777222; \d+ distinct progress values/);
    expect(stdout).toContain('workspace root after the job: empty');
    expect(stdout).toContain('shutdown: exit status 0, signal none, escalation none');
    expect(stdout.trim().split('\n').at(-1)).toBe('RESULT: PASS');
    expect(readdirSync(roots.base).sort()).toEqual(['in', 'work']);
  }, LONG);

  it('stops running staging at end of input and exits only after cleanup and settlement', async () => {
    const roots = makeRoots();
    writeFixture(path.join(roots.inputRoot, 'large.bin'), LARGE_BYTES);
    const worker = await start(roots);
    await worker.jobRequest('job_submit', { submission: 1, job: stageJob('a', 'large.bin', true) });
    await waitFor(worker, 1, (job) => job.state === 'running' && job.progress.completed > 0, 'running');
    const exit = await worker.close();
    expect(exit).toMatchObject({ code: 0, signal: null, escalation: 'none' });
    const { stderr } = worker.diagnostics();
    expect(stderr).toContain('waiting for 1 running job(s) to settle');
    expect(stderr).toMatch(/job engine settled\n$/);
    expect(workspaces(roots)).toEqual([]);
  }, LONG);
});
