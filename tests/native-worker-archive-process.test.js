// Native Archive execution through the real worker's job-qualification
// composition with the codec: the Rust engine admits and schedules the job,
// prepares private input, admits and supervises the fixed Node.js codec
// adapter, streams its output into a private stage, validates it and cleans
// up. Gated like tests/native-worker-jobs-process.test.js:
// CREATORCRATE_NATIVE_WORKER names a Linux worker built from native/, and
// CREATORCRATE_NATIVE_QUALIFICATION makes a missing worker fail the suite.
//
// The test only creates disposable inputs, submits, queries and cancels, and
// inspects the disposable roots and /proc afterwards. Every job state and all
// progress come from the worker.
import { execFileSync } from 'node:child_process';
import { randomFillSync } from 'node:crypto';
import {
  closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, writeFileSync, writeSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NativeWorkerError, startNativeWorker } from '../src/native/worker-supervisor.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
const FAULT_ADAPTER = fileURLToPath(new URL('./helpers/codec-fault-adapter.js', import.meta.url));
const FAST = { gracefulExitTimeoutMs: 30_000, terminateTimeoutMs: 1000, killTimeoutMs: 2000 };
const MIB = 1024 * 1024;
const LONG = 180_000;

function assertLinuxWorker() {
  if (!WORKER) throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  const buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  if (!/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux creatorcrate-native-worker:\n${buildInfo}`);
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

const created = [];
function makeRoots() {
  const base = mkdtempSync(path.join(tmpdir(), 'creatorcrate-archive-test-'));
  const roots = { base, inputRoot: path.join(base, 'in'), workspaceRoot: path.join(base, 'work') };
  mkdirSync(roots.inputRoot);
  mkdirSync(roots.workspaceRoot);
  created.push(roots);
  return roots;
}
afterEach(() => {
  for (const roots of created.splice(0)) rmSync(roots.base, { recursive: true, force: true });
});

// Random 1 MiB blocks.
function writeRandom(file, bytes) {
  mkdirSync(path.dirname(file), { recursive: true });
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

function write(roots, name, data) {
  const file = path.join(roots.inputRoot, name);
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, data);
}

const archiveJob = (project, format, entries, verify = true) => ({ kind: 'archive', project, format, entries, verify });

// Live (not zombie) processes whose parent is `ppid` and whose command line
// names the codec adapter.
function codecChildren(ppid) {
  const found = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, 'utf8');
      const [state, parent] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      const cmdline = readFileSync(`/proc/${name}/cmdline`, 'utf8');
      if (Number(parent) === ppid && state !== 'Z' && cmdline.includes('adapter')) found.push(Number(name));
    } catch {
      // The process ended while being read.
    }
  }
  return found;
}

function alive(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    return !/^[ZX]/.test(stat.slice(stat.lastIndexOf(')') + 2));
  } catch {
    return false;
  }
}

describe.skipIf(!RUN_WORKER_TESTS)('native Archive execution through the compiled worker', () => {
  if (RUN_WORKER_TESTS) assertLinuxWorker();
  const start = (roots, codec = true, options = {}) => startNativeWorker({
    executable: WORKER, ...FAST, qualifyJobs: { inputRoot: roots.inputRoot, workspaceRoot: roots.workspaceRoot, codec }, ...options,
  });

  async function waitFor(worker, jobId, predicate, what, timeoutMs = 120_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const job = await worker.jobRequest('job_query', { job_id: jobId });
      if (predicate(job)) return job;
      if (Date.now() > deadline) throw new Error(`job ${jobId} never became ${what}: ${JSON.stringify(job)}`);
      await delay(2);
    }
  }
  const terminal = (job) => ['succeeded', 'failed', 'cancelled'].includes(job.state);
  const settle = (worker, jobId) => waitFor(worker, jobId, terminal, 'terminal');
  let submission = 0;
  const submit = (worker, job) => worker.jobRequest('job_submit', { submission: ++submission, job });

  it('encodes, validates and cleans up ZIP and CBZ archives in request order', async () => {
    const roots = makeRoots();
    write(roots, 'pages/z-first.jpg', Buffer.from('first page bytes'));
    write(roots, 'pages/a-last.jpg', Buffer.from('last page'.repeat(10_000)));
    write(roots, 'pages/empty.jpg', Buffer.alloc(0));
    writeRandom(path.join(roots.inputRoot, 'pages/large.jpg'), 3 * MIB + 5);
    const entries = [
      { input: 'pages/z-first.jpg', name: '001.jpg' },
      { input: 'pages/large.jpg', name: 'nested/002 ünï.jpg' },
      { input: 'pages/empty.jpg', name: '003.jpg' },
      { input: 'pages/a-last.jpg', name: '004.jpg' },
    ];
    const worker = await start(roots);
    expect(worker.identity.capabilities).toEqual(['jobs']);
    for (const [format, verify] of [['zip', true], ['cbz', true], ['cbz', false]]) {
      const { job_id: jobId } = await submit(worker, archiveJob('p', format, entries, verify));
      const job = await settle(worker, jobId);
      expect(job, JSON.stringify(job)).toMatchObject({ state: 'succeeded', kind: 'archive' });
      expect(job.progress.completed).toBe(job.progress.total);
      expect(job.progress.total).toBe(2 * (16 + 3 * MIB + 5 + 90_000));
    }
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, settled: true });
    expect(codecChildren(worker.pid)).toEqual([]);
    const { stderr } = worker.diagnostics();
    expect(stderr).toMatch(/codec zip_encode pid \d+: exited with status 0, reaped; peak rss \d+ kB; completed/);
    expect(stderr).toMatch(/codec zip_verify pid \d+: exited with status 0, reaped/);
    expect(stderr).toMatch(/codec zip_inspect pid \d+: exited with status 0, reaped/);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('reports input, request and composition failures without residue', async () => {
    const roots = makeRoots();
    write(roots, 'a.jpg', Buffer.from('a'));
    mkdirSync(path.join(roots.inputRoot, 'dir'));
    const worker = await start(roots);
    const cases = [
      [[{ input: 'a.jpg', name: 'a' }, { input: 'missing.jpg', name: 'b' }], /open input missing\.jpg: not found/],
      [[{ input: 'dir', name: 'a' }], /open input dir: not a regular file/],
    ];
    for (const [entries, failure] of cases) {
      const { job_id: jobId } = await submit(worker, archiveJob('p', 'zip', entries));
      const job = await settle(worker, jobId);
      expect(job.state).toBe('failed');
      expect(job.failure).toMatch(failure);
    }
    for (const job of [
      archiveJob('p', '7z', [{ input: 'a.jpg', name: 'a' }]),
      archiveJob('p', 'zip', [{ input: '../outside', name: 'a' }]),
      archiveJob('p', 'zip', [{ input: 'a.jpg', name: 'A' }, { input: 'a.jpg', name: 'a' }]),
    ]) {
      const err = await rejectionOf(submit(worker, job));
      expect(err).toBeInstanceOf(WorkerErrorResponse);
      expect(err.code).toBe('malformed_message');
    }
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    await worker.close();

    // Without the codec composition the kind is unsupported.
    const plain = await start(roots, false);
    const err = await rejectionOf(submit(plain, archiveJob('p', 'zip', [{ input: 'a.jpg', name: 'a' }])));
    expect(err.code).toBe('unsupported_job');
    await plain.close();

    // The codec must name existing absolute files.
    const bad = await rejectionOf(start(roots, { node: process.execPath, adapter: path.join(roots.base, 'missing.js') }));
    expect(bad).toBeInstanceOf(NativeWorkerError);
    expect(bad.exit).toMatchObject({ code: 1 });
    expect(bad.diagnostics.stderr).toContain('cannot use the codec');
  }, LONG);

  it('rejects an incomplete archive from a codec that exits successfully', async () => {
    const roots = makeRoots();
    write(roots, 'a.jpg', Buffer.from('page a'.repeat(1000)));
    write(roots, 'b.jpg', Buffer.from('page b'));
    const worker = await start(roots, { node: process.execPath, adapter: FAULT_ADAPTER });
    const { job_id: jobId } = await submit(worker, archiveJob('p', 'cbz', [
      { input: 'a.jpg', name: '1.jpg' }, { input: 'b.jpg', name: '2.jpg' },
    ], false));
    const job = await settle(worker, jobId);
    expect(job.state).toBe('failed');
    expect(job.failure).toMatch(/^codec zip_inspect: exited with status 1; stderr: codec-adapter zip_inspect: /);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    await worker.close();
  }, LONG);

  it('rejects an archive with malformed local metadata from a codec that exits successfully', async () => {
    const roots = makeRoots();
    write(roots, 'a.jpg', Buffer.from('page a'.repeat(1000)));
    write(roots, 'b.jpg', Buffer.from('page b'));
    const worker = await start(roots, { node: process.execPath, adapter: FAULT_ADAPTER });
    for (const [fault, refusal] of [
      ['fault-descriptor-crc.jpg', 'entry "2.jpg" has a data descriptor that disagrees with the directory'],
      ['fault-unflagged.jpg', 'entry "fault-unflagged.jpg" has a local CRC or size that disagrees with the directory'],
    ]) {
      const entries = [{ input: 'a.jpg', name: fault }, { input: 'b.jpg', name: '2.jpg' }];
      for (const [verify, operation] of [[false, 'zip_inspect'], [true, 'zip_verify']]) {
        const { job_id: jobId } = await submit(worker, archiveJob('p', 'cbz', entries, verify));
        const job = await settle(worker, jobId);
        expect(job.state, `${fault} ${operation}`).toBe('failed');
        expect(job.failure).toBe(`codec ${operation}: exited with status 1; stderr: codec-adapter ${operation}: ${refusal}`);
        expect(readdirSync(roots.workspaceRoot)).toEqual([]);
        expect(codecChildren(worker.pid)).toEqual([]);
      }
    }
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, settled: true });
    expect(worker.diagnostics().stderr).toMatch(/codec zip_inspect pid \d+: exited with status 1, reaped/);
    await worker.close();
  }, LONG);

  it('refuses conflicting entry names at admission and NFC-equal names at validation', async () => {
    const roots = makeRoots();
    write(roots, 'a.jpg', Buffer.from('a'));
    const worker = await start(roots);
    // Admission: refused before any job exists.
    for (const names of [['pages', 'Pages/001.jpg'], ['Pages/001.jpg', 'pages'], ['pages', 'pages/001.jpg'], ['C:/abs.jpg']]) {
      const err = await rejectionOf(submit(worker, archiveJob('p', 'cbz', names.map((name) => ({ input: 'a.jpg', name })))));
      expect(err, names.join(' + ')).toBeInstanceOf(WorkerErrorResponse);
      expect(err.code).toBe('malformed_message');
    }
    // NFC-equal names pass the Rust admission, which does not normalize, and
    // the completed-stage validation refuses them as the Archive reader does.
    const { job_id: jobId } = await submit(worker, archiveJob('p', 'cbz', [
      { input: 'a.jpg', name: 'caf\u00e9.jpg' }, { input: 'a.jpg', name: 'cafe\u0301.jpg' },
    ], false));
    const job = await settle(worker, jobId);
    expect(job.state).toBe('failed');
    expect(job.failure).toBe('codec zip_inspect: exited with status 1; stderr: codec-adapter zip_inspect: '
      + 'Archive contains member paths that differ only by case or normalization.');
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    // Distinct non-ASCII names are archived.
    const { job_id: valid } = await submit(worker, archiveJob('p', 'cbz', [
      { input: 'a.jpg', name: 'caf\u00e9/001.jpg' }, { input: 'a.jpg', name: '日本/頁.jpg' }, { input: 'a.jpg', name: 'page' },
      { input: 'a.jpg', name: 'pages/001.jpg' },
    ]));
    expect((await settle(worker, valid)).state).toBe('succeeded');
    await worker.close();
  }, LONG);

  it('runs one codec at a time, lets a waiter be cancelled, and stops a running codec', async () => {
    const roots = makeRoots();
    writeRandom(path.join(roots.inputRoot, 'big-a.bin'), 256 * MIB);
    writeRandom(path.join(roots.inputRoot, 'big-b.bin'), 16 * MIB);
    write(roots, 'small.bin', Buffer.from('small'));
    const worker = await start(roots);
    const big = (input) => [{ input, name: `${input}.jpg` }];
    const { job_id: a } = await submit(worker, archiveJob('a', 'zip', big('big-a.bin')));
    await waitFor(worker, a, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    expect((await worker.jobRequest('engine_query')).codec_active).toBe(1);
    const [codecPid] = codecChildren(worker.pid);
    expect(codecPid).toBeGreaterThan(0);

    // A second job prepares beside it, then waits for the codec.
    const { job_id: b } = await submit(worker, archiveJob('b', 'zip', big('big-b.bin')));
    await waitFor(worker, b, (job) => job.progress.total > 0 && job.progress.completed === job.progress.total / 2, 'prepared');
    const engine = await worker.jobRequest('engine_query');
    expect(engine).toMatchObject({ running: 2, codec_active: 1 });
    expect(codecChildren(worker.pid)).toHaveLength(1);
    expect((await worker.jobRequest('job_cancel', { job_id: b })).stop_requested).toBe(true);
    expect((await settle(worker, b)).state).toBe('cancelled');
    expect((await worker.jobRequest('job_query', { job_id: a })).state).toBe('running');

    // Cancelling the running job kills its codec, which is reaped before the
    // job settles; its workspace is removed.
    expect((await worker.jobRequest('job_cancel', { job_id: a })).stop_requested).toBe(true);
    expect((await settle(worker, a)).state).toBe('cancelled');
    expect(alive(codecPid)).toBe(false);
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, settled: true });
    expect(worker.diagnostics().stderr).toMatch(new RegExp(`codec zip_encode pid ${codecPid}: was terminated by signal 9, reaped; .*; stopped`));

    // The engine and codec remain usable.
    const { job_id: c } = await submit(worker, archiveJob('a', 'zip', [{ input: 'small.bin', name: 's' }]));
    expect((await settle(worker, c)).state).toBe('succeeded');
    await worker.close();
  }, LONG);

  it('shuts down with a codec active: cancels queued jobs, closes admission, reaps the codec and exits cleanly', async () => {
    const roots = makeRoots();
    writeRandom(path.join(roots.inputRoot, 'big.bin'), 256 * MIB);
    write(roots, 'small.bin', Buffer.from('small'));
    const worker = await start(roots);
    const small = [{ input: 'small.bin', name: 's' }];
    const { job_id: a } = await submit(worker, archiveJob('a', 'zip', [{ input: 'big.bin', name: 'big.jpg' }]));
    await waitFor(worker, a, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    const [codecPid] = codecChildren(worker.pid);
    expect(alive(codecPid)).toBe(true);
    // b prepares on the second slot and waits for the codec; c waits for
    // project a, d for an execution slot.
    const { job_id: b } = await submit(worker, archiveJob('b', 'zip', small));
    await waitFor(worker, b, (job) => job.progress.total > 0 && job.progress.completed === job.progress.total / 2, 'prepared');
    const { job_id: c } = await submit(worker, archiveJob('a', 'zip', small));
    const { job_id: d } = await submit(worker, archiveJob('d', 'zip', small));

    const shutdown = await worker.jobRequest('engine_shutdown');
    expect(shutdown).toMatchObject({
      admission: 'stopping', queued: 0, running: 2, stopping: 2, codec_active: 1, settled: false,
    });
    for (const id of [c, d]) expect((await worker.jobRequest('job_query', { job_id: id })).state).toBe('cancelled');
    expect((await rejectionOf(submit(worker, archiveJob('e', 'zip', small)))).code).toBe('admission_closed');
    expect((await worker.ping('stopping')).payload).toBe('stopping');

    for (const id of [a, b]) expect((await settle(worker, id)).state).toBe('cancelled');
    expect(alive(codecPid)).toBe(false);
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({
      admission: 'stopping', running: 0, queued: 0, codec_active: 0, settled: true,
    });
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
    const { stderr } = worker.diagnostics();
    expect(stderr).toMatch(new RegExp(`codec zip_encode pid ${codecPid}: was terminated by signal 9, reaped; .*; stopped`));
    expect(stderr).toMatch(/job engine settled\n$/);
  }, LONG);

  it('drains with a codec active: refuses new work and lets the accepted job finish', async () => {
    const roots = makeRoots();
    writeRandom(path.join(roots.inputRoot, 'big.bin'), 64 * MIB);
    const worker = await start(roots);
    const { job_id: a } = await submit(worker, archiveJob('a', 'zip', [{ input: 'big.bin', name: 'big.jpg' }]));
    await waitFor(worker, a, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    expect(await worker.jobRequest('engine_drain')).toMatchObject({ admission: 'draining', running: 1, codec_active: 1, settled: false });
    expect((await rejectionOf(submit(worker, archiveJob('b', 'zip', [{ input: 'big.bin', name: 'b' }])))).code).toBe('admission_closed');
    expect((await settle(worker, a)).state).toBe('succeeded');
    expect(await worker.jobRequest('engine_query')).toMatchObject({ admission: 'draining', running: 0, codec_active: 0, settled: true });
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, LONG);

  it('stops a codec job at end of input and exits only after reaping and cleanup', async () => {
    const roots = makeRoots();
    writeRandom(path.join(roots.inputRoot, 'big.bin'), 128 * MIB);
    const worker = await start(roots);
    const { job_id: a } = await submit(worker, archiveJob('a', 'zip', [{ input: 'big.bin', name: 'big.jpg' }]));
    await waitFor(worker, a, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    const [codecPid] = codecChildren(worker.pid);
    expect(await worker.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
    expect(alive(codecPid)).toBe(false);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    const { stderr } = worker.diagnostics();
    expect(stderr).toContain('waiting for 1 running job(s) to settle');
    expect(stderr).toMatch(new RegExp(`codec zip_encode pid ${codecPid}: .*reaped`));
    expect(stderr).toMatch(/job engine settled\n$/);
  }, LONG);

  it('takes the codec process down with a worker that is killed, reporting no clean shutdown', async () => {
    const roots = makeRoots();
    writeRandom(path.join(roots.inputRoot, 'big.bin'), 128 * MIB);
    const worker = await start(roots);
    const { job_id: jobId } = await submit(worker, archiveJob('p', 'zip', [{ input: 'big.bin', name: 'big.jpg' }]));
    await waitFor(worker, jobId, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    const [codecPid] = codecChildren(worker.pid);
    expect(alive(codecPid)).toBe(true);
    process.kill(worker.pid, 'SIGKILL');
    const deadline = Date.now() + 10_000;
    while (alive(codecPid)) {
      if (Date.now() > deadline) throw new Error(`codec ${codecPid} outlived its killed worker`);
      await delay(10);
    }
    // The connection loss is reported as such; no job outcome is synthesized
    // and the exit is not a confirmed clean shutdown.
    expect(await worker.close()).toMatchObject({ code: null, signal: 'SIGKILL' });
    expect(worker.failure.code).toBe('worker_exited');
    expect((await rejectionOf(worker.jobRequest('job_query', { job_id: jobId }))).code).toBe('not_connected');
    expect(worker.diagnostics().stderr).not.toContain('job engine settled');
    // No cleanup ran: the killed worker's workspace remains, which is the
    // accepted limitation without durable recovery.
    expect(readdirSync(roots.workspaceRoot).length).toBeGreaterThan(0);
  }, LONG);
});
