// Filesystem qualification with the compiled Rust worker, gated like the other
// native process suites: CREATORCRATE_NATIVE_WORKER names a Linux worker built
// from native/, and CREATORCRATE_NATIVE_QUALIFICATION makes a missing or
// unusable worker fail the suite instead of skipping it.
//
// The responsiveness case runs a real native filesystem call that blocks in
// the kernel (opening and reading a FIFO with no writer) in a worker process,
// and shows that the Node event loop and a supervised worker connection stay
// responsive until the test releases it.
import { execFile, execFileSync, spawn } from 'node:child_process';
import { chmodSync, readFileSync } from 'node:fs';
import { chmod, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { monitorEventLoopDelay } from 'node:perf_hooks';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { afterEach, describe, expect, it } from 'vitest';
import { startNativeWorker } from '../src/native/worker-supervisor.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
// Generous for a shared container host; a blocked call on the event loop
// itself would show the whole blocked window (over 1,500 ms).
const MAX_EVENT_LOOP_DELAY_MS = 250;
const BLOCKED_WINDOW_MS = 1500;

function checkWorker() {
  if (!WORKER) {
    throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  }
  let buildInfo;
  try {
    buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  } catch (err) {
    throw new Error(`native worker ${WORKER} is not usable: ${err.message}`);
  }
  if (!/^creatorcrate-native-worker \d+\.\d+\.\d+\n/.test(buildInfo) || !/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux creatorcrate-native-worker:\n${buildInfo}`);
  }
}

function procState(pid) {
  // Field 3 of /proc/<pid>/stat, after the parenthesized command name.
  const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
  return stat.slice(stat.lastIndexOf(')') + 2).split(' ')[0];
}

async function readProc(pid, file) {
  try {
    return (await readFile(`/proc/${pid}/${file}`, 'utf8')).trim();
  } catch (err) {
    return `unavailable (${err.code})`;
  }
}

describe.skipIf(!RUN_WORKER_TESTS)('native filesystem qualification with the compiled worker', () => {
  // Throwing while collecting fails the suite rather than skipping it.
  if (RUN_WORKER_TESTS) checkWorker();

  const cleanups = [];
  afterEach(async () => {
    while (cleanups.length) await cleanups.pop()();
  });

  async function scratch() {
    const dir = await mkdtemp(path.join(os.tmpdir(), 'creatorcrate-fsqual-'));
    cleanups.push(() => rm(dir, { recursive: true, force: true }));
    return dir;
  }

  it('keeps the event loop and a supervised worker responsive while a native filesystem call is blocked', async () => {
    const dir = await scratch();
    const fifo = path.join(dir, 'blocked');
    execFileSync('mkfifo', [fifo]);

    const supervised = await startNativeWorker({ executable: WORKER });
    cleanups.push(() => supervised.close().catch(() => {}));
    const histogram = monitorEventLoopDelay({ resolution: 10 });
    histogram.enable();

    const blocked = spawn(WORKER, ['--qualify-blocking-read', dir, 'blocked'], { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    blocked.stdout.on('data', (chunk) => (stdout += chunk));
    blocked.stderr.on('data', (chunk) => (stderr += chunk));
    const exited = new Promise((resolve) => blocked.on('exit', (code, signal) => resolve({ code, signal })));
    cleanups.push(() => {
      if (blocked.exitCode === null && blocked.signalCode === null) blocked.kill('SIGKILL');
      return exited;
    });

    // Sleeping in the kernel, not merely not yet started.
    await expect.poll(() => procState(blocked.pid), { timeout: 5000 }).toBe('S');
    const wchan = await readProc(blocked.pid, 'wchan');

    const started = Date.now();
    let pings = 0;
    let ticks = 0;
    const ticker = setInterval(() => ticks++, 50);
    while (Date.now() - started < BLOCKED_WINDOW_MS) {
      const reply = await supervised.ping(`during block ${pings}`);
      expect(reply.payload).toBe(`during block ${pings}`);
      pings++;
      await delay(100);
    }
    clearInterval(ticker);
    expect(blocked.exitCode).toBeNull();
    expect(stdout).toBe('');
    expect(procState(blocked.pid)).toBe('S');

    // Release: a writer connects, writes and closes, ending the native read.
    await writeFile(fifo, 'released');
    expect(await exited).toEqual({ code: 0, signal: null });
    histogram.disable();
    expect(stdout).toBe('read 8 bytes\n');
    expect(stderr).toBe('');

    const maxDelayMs = histogram.max / 1e6;
    console.log(
      `blocked worker pid ${blocked.pid} wchan ${wchan}; ${pings} supervised pings and ${ticks} 50 ms timer ticks ` +
        `in ${BLOCKED_WINDOW_MS} ms; event loop delay max ${maxDelayMs.toFixed(1)} ms, ` +
        `mean ${(histogram.mean / 1e6).toFixed(1)} ms`,
    );
    expect(pings).toBeGreaterThanOrEqual(5);
    expect(ticks).toBeGreaterThanOrEqual(BLOCKED_WINDOW_MS / 50 - 5);
    expect(maxDelayMs).toBeLessThan(MAX_EVENT_LOOP_DELAY_MS);

    expect((await supervised.ping('after release')).payload).toBe('after release');
    expect(await supervised.close()).toMatchObject({ code: 0, signal: null, escalation: 'none' });
  }, 20_000);

  it('passes every filesystem check with the executable, as an unprivileged identity, without blocking the event loop', async () => {
    if (process.getuid() === 0) {
      throw new Error('filesystem qualification must run as an unprivileged identity to establish permission denial');
    }
    const root = await scratch();
    await writeFile(path.join(root, 'unrelated.txt'), 'keep');
    const histogram = monitorEventLoopDelay({ resolution: 10 });
    histogram.enable();
    const { stdout, stderr } = await promisify(execFile)(
      WORKER,
      ['--qualify-filesystem', root, '--large-file-bytes', String(64 * 1024 * 1024 + 3)],
      { encoding: 'utf8', maxBuffer: 1024 * 1024 },
    );
    histogram.disable();
    console.log(stdout);
    expect(stderr).toBe('');
    const results = stdout.split('\n').filter((line) => line.startsWith('['));
    expect(results).toHaveLength(12);
    for (const line of results) expect(line).toMatch(/^\[PASS\] /);
    expect(stdout).toContain(`identity: uid ${process.getuid()} `);
    expect(stdout).toMatch(/\ncleanup: removed creatorcrate-fs-qualification-\d+-\d+\n/);
    expect(stdout.endsWith('RESULT: PASS\n')).toBe(true);
    expect(await readdir(root)).toEqual(['unrelated.txt']);
    expect(histogram.max / 1e6).toBeLessThan(MAX_EVENT_LOOP_DELAY_MS);
  }, 120_000);

  // Runs the qualification and calls onRunDirectory(name, child) once stdout
  // has announced the run directory. The 64 MiB large file keeps the checks
  // running well past that point.
  function qualifyUntilRunDirectory(root, onRunDirectory) {
    const child = spawn(WORKER, ['--qualify-filesystem', root, '--large-file-bytes', String(64 * 1024 * 1024 + 3)], {
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    let runName = null;
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
      const match = /^run directory: (\S+)\n/m.exec(stdout);
      if (runName === null && match) {
        runName = match[1];
        onRunDirectory(runName, child);
      }
    });
    child.stdout.on('error', () => {});
    child.stderr.on('data', (chunk) => (stderr += chunk));
    return new Promise((resolve) =>
      child.on('close', (code, signal) => resolve({ code, signal, stdout, stderr, runName })),
    );
  }

  it('removes its run directory and fails when stdout closes after the run directory is announced', async () => {
    const root = await scratch();
    await writeFile(path.join(root, 'unrelated.txt'), 'keep');
    const result = await qualifyUntilRunDirectory(root, (_name, child) => child.stdout.destroy());
    console.log(result.stderr);
    expect(result.runName).toMatch(/^creatorcrate-fs-qualification-\d+-\d+$/);
    expect(result).toMatchObject({ code: 1, signal: null });
    expect(result.stdout).not.toContain('RESULT: PASS');
    expect(result.stderr).toMatch(
      /^creatorcrate-native-worker: filesystem qualification report could not be written: BrokenPipe: /,
    );
    expect(result.stderr).toContain(`\ncreatorcrate-native-worker: cleanup: removed ${result.runName}\n`);
    expect(result.stderr.endsWith('\ncreatorcrate-native-worker: RESULT: FAIL\n')).toBe(true);
    expect(await readdir(root)).toEqual(['unrelated.txt']);
    expect(await readFile(path.join(root, 'unrelated.txt'), 'utf8')).toBe('keep');
  }, 120_000);

  it('fails when its run directory cannot be removed, as an unprivileged identity', async () => {
    if (process.getuid() === 0) {
      throw new Error('cleanup denial must be arranged as an unprivileged identity');
    }
    const root = await scratch();
    // Runs before the scratch removal, which needs the root writable again.
    cleanups.push(() => chmod(root, 0o700));
    await writeFile(path.join(root, 'unrelated.txt'), 'keep');
    // A read-only root denies unlinking the run directory's own entry.
    const result = await qualifyUntilRunDirectory(root, () => chmodSync(root, 0o500));
    console.log(result.stdout);
    expect(result).toMatchObject({ code: 1, signal: null, stderr: '' });
    const results = result.stdout.split('\n').filter((line) => line.startsWith('['));
    expect(results).toHaveLength(12);
    for (const line of results) expect(line).toMatch(/^\[PASS\] /);
    const runPath = path.join(root, result.runName);
    expect(result.stdout).toContain(`\ncleanup: could not remove ${runPath}: PermissionDenied: `);
    expect(result.stdout).not.toContain('RESULT: PASS');
    expect(result.stdout.endsWith('\nRESULT: FAIL\n')).toBe(true);
    expect((await readdir(root)).sort()).toEqual([result.runName, 'unrelated.txt']);
    expect(await readdir(runPath)).toEqual([]);
    expect(await readFile(path.join(root, 'unrelated.txt'), 'utf8')).toBe('keep');
  }, 120_000);

  it('fails with a diagnostic for an unavailable root', async () => {
    const dir = await scratch();
    const missing = path.join(dir, 'missing');
    const err = await promisify(execFile)(WORKER, ['--qualify-filesystem', missing], { encoding: 'utf8' }).then(
      () => {
        throw new Error('expected exit status 1');
      },
      (e) => e,
    );
    expect(err.code).toBe(1);
    expect(err.stdout).toBe(`filesystem qualification root: ${missing}\nroot: cannot open: NotFound: No such file or directory (os error 2)\nRESULT: FAIL\n`);
  });
});
