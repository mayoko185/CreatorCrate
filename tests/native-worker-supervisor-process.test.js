// Supervisor lifecycle with the compiled Rust worker. Gated like
// tests/native-worker-protocol-process.test.js: CREATORCRATE_NATIVE_WORKER
// names a Linux worker built from native/, and CREATORCRATE_NATIVE_QUALIFICATION
// makes a missing or unusable worker fail the suite instead of skipping it.
import { execFile, execFileSync } from 'node:child_process';
import { mkdtemp, rm, symlink } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { describe, expect, it } from 'vitest';
import { NativeWorkerError, startNativeWorker } from '../src/native/worker-supervisor.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
const QUALIFY = fileURLToPath(new URL('../src/native/qualify-worker.js', import.meta.url));
const FAST = { gracefulExitTimeoutMs: 400, terminateTimeoutMs: 400, killTimeoutMs: 2000 };

function readBuildInfo() {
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
  return buildInfo;
}

function pidGone(pid) {
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err.code === 'ESRCH';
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

function expectWorkerError(err, code) {
  expect(err).toBeInstanceOf(NativeWorkerError);
  expect(err.code).toBe(code);
}

describe.skipIf(!RUN_WORKER_TESTS)('native worker supervisor with the compiled worker', () => {
  // Throwing while collecting fails the suite rather than skipping it.
  const buildInfo = RUN_WORKER_TESTS ? readBuildInfo() : '';
  const field = (name) => buildInfo.match(new RegExp(`^${name}: (.+)$`, 'm'))?.[1];
  const start = (options = {}) => startNativeWorker({ executable: WORKER, ...FAST, ...options });

  it('starts, validates the handshake, pings and exits cleanly at end of input', async () => {
    const worker = await start();
    expect(worker.identity).toMatchObject({
      protocol: 2,
      name: 'creatorcrate-native-worker',
      version: buildInfo.split('\n')[0].split(' ')[1],
      target: field('target'),
      profile: field('profile'),
    });
    for (const payload of ['first', undefined, 'ü✓', 'x'.repeat(60_000)]) {
      expect((await worker.ping(payload)).payload).toBe(payload);
    }
    const pid = worker.pid;
    const exit = await worker.close();
    expect(exit).toEqual({ pid, code: 0, signal: null, escalation: 'none' });
    expect(pidGone(pid)).toBe(true);
    const { stderr } = worker.diagnostics();
    expect(stderr).toContain('protocol session started (protocol 2)');
    expect(stderr).toContain('input ended');
  });

  it('makes repeated shutdown safe', async () => {
    const worker = await start();
    const [a, b] = [worker.close(), worker.close()];
    expect(b).toBe(a);
    expect((await a).code).toBe(0);
    expect(await worker.close()).toBe(await a);
    expectWorkerError(await rejectionOf(worker.ping('late')), 'closed');
  });

  it('detects an externally killed worker', async () => {
    const worker = await start();
    process.kill(worker.pid, 'SIGKILL');
    expect(await worker.exited).toMatchObject({ code: null, signal: 'SIGKILL' });
    await expect.poll(() => worker.state).toBe('failed');
    expectWorkerError(worker.failure, 'worker_exited');
    expect(worker.failure.message).toContain('signal SIGKILL');
    expectWorkerError(await rejectionOf(worker.ping()), 'not_connected');
    expect((await worker.close()).signal).toBe('SIGKILL');
  });

  // A stopped process reads nothing and leaves SIGTERM pending, so only
  // SIGKILL ends it: the real worker standing in for a hung one.
  it('times out a ping to an unresponsive worker and terminates it', async () => {
    const worker = await start();
    const pid = worker.pid;
    process.kill(pid, 'SIGSTOP');
    expectWorkerError(await rejectionOf(worker.ping('x', { timeoutMs: 200 })), 'request_timeout');
    const exit = await worker.close();
    expect(exit).toMatchObject({ signal: 'SIGKILL', escalation: 'SIGKILL' });
    expect(pidGone(pid)).toBe(true);
  });

  it('escalates shutdown of an unresponsive worker to SIGKILL and confirms exit', async () => {
    const worker = await start();
    const pid = worker.pid;
    process.kill(pid, 'SIGSTOP');
    const exit = await worker.close();
    expect(exit).toEqual({ pid, code: null, signal: 'SIGKILL', escalation: 'SIGKILL' });
    expect(pidGone(pid)).toBe(true);
  });

  async function expectQualificationPass(entry) {
    const { stdout } = await promisify(execFile)(process.execPath, [entry, '--worker', WORKER], { encoding: 'utf8' });
    expect(stdout).toContain(`handshake: protocol 2, creatorcrate-native-worker ${buildInfo.split('\n')[0].split(' ')[1]}, target ${field('target')}`);
    expect(stdout).toMatch(/ping 3: echoed \d+ bytes/);
    expect(stdout).toContain('shutdown: exit status 0, signal none, escalation none');
    expect(stdout).toContain('pid signalable afterwards: no (ESRCH)');
    expect(stdout).toContain('input ended');
    expect(stdout.trim().split('\n').at(-1)).toBe('RESULT: PASS');
  }

  it('passes the explicit qualification entry point', async () => {
    await expectQualificationPass(QUALIFY);
  });

  it('passes the explicit qualification entry point invoked through a symbolic link', async () => {
    const dir = await mkdtemp(path.join(os.tmpdir(), 'creatorcrate-qualify-link-'));
    try {
      const link = path.join(dir, 'qualify-worker.js');
      await symlink(QUALIFY, link);
      await expectQualificationPass(link);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});
