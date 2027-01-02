// Supervisor lifecycle and failure handling against a controlled stand-in
// worker (tests/helpers/native-worker-fixture.js) run through the Node
// executable. Needs no native worker; the real-worker path is covered by
// tests/native-worker-supervisor-process.test.js.
import { execFile } from 'node:child_process';
import { chmod, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { WORKER_PROTOCOL, WorkerErrorResponse } from '../src/native/worker-protocol.js';
import {
  CODEC_ADAPTER, NativeWorkerError, bundledWorkerPath, nativeDatabaseReleased, startNativeWorker,
} from '../src/native/worker-supervisor.js';

const FIXTURE = fileURLToPath(new URL('./helpers/native-worker-fixture.js', import.meta.url));
const QUALIFY = fileURLToPath(new URL('../src/native/qualify-worker.js', import.meta.url));
const POSIX = process.platform !== 'win32';
const FAST = {
  startupTimeoutMs: 2000,
  requestTimeoutMs: 2000,
  gracefulExitTimeoutMs: 400,
  terminateTimeoutMs: 1000,
  killTimeoutMs: 1000,
};

const MAX_TIMEOUT_MS = 2 ** 31 - 1;
const TIMEOUT_OPTIONS = ['startupTimeoutMs', 'requestTimeoutMs', 'gracefulExitTimeoutMs', 'terminateTimeoutMs', 'killTimeoutMs'];
const INVALID_TIMEOUTS = [
  0, -0, -1, -MAX_TIMEOUT_MS, MAX_TIMEOUT_MS + 1, 2 ** 53, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY,
  Number.NaN, 0.5, 1.5, MAX_TIMEOUT_MS - 0.5, '1000', null,
];

function startFixture(mode, options = {}) {
  return startNativeWorker({ executable: process.execPath, leadingArgs: [FIXTURE, mode], ...FAST, ...options });
}

async function rejectionOf(promise) {
  try {
    await promise;
  } catch (err) {
    return err;
  }
  throw new Error('expected the promise to reject');
}

function pidGone(pid) {
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err.code === 'ESRCH';
  }
}

function expectWorkerError(err, code) {
  expect(err).toBeInstanceOf(NativeWorkerError);
  expect(err.code).toBe(code);
}

// Startup failures must not leave a process behind: the error reports a
// confirmed exit and the PID is gone.
function expectTerminated(err) {
  expect(err.exit).toBeTruthy();
  expect(err.exit.code !== null || err.exit.signal !== null).toBe(true);
  expect(pidGone(err.exit.pid)).toBe(true);
}

const LISTENED = {
  child: ['error', 'exit', 'close'],
  stdin: ['error'],
  stdout: ['data', 'end', 'error'],
  stderr: ['data', 'error'],
};

function listenerCounts(child) {
  return Object.fromEntries(Object.entries(LISTENED).map(([part, events]) => {
    const emitter = part === 'child' ? child : child[part];
    return [part, events.map((event) => emitter.listenerCount(event))];
  }));
}

function activeCounts() {
  const counts = { Timeout: 0, ProcessWrap: 0, PipeWrap: 0 };
  for (const resource of process.getActiveResourcesInfo()) {
    if (resource in counts) counts[resource] += 1;
  }
  return counts;
}

// process.emitWarning delivers 'warning' on a later tick.
async function timeoutOverflowWarnings(run) {
  const warnings = [];
  const onWarning = (warning) => { if (warning.name === 'TimeoutOverflowWarning') warnings.push(warning); };
  process.on('warning', onWarning);
  try {
    await run();
    await new Promise((resolve) => setImmediate(resolve));
  } finally {
    process.off('warning', onWarning);
  }
  return warnings;
}

// Handle teardown completes on a later turn of the event loop.
async function settledActiveCounts(expected) {
  for (let i = 0; i < 50; i += 1) {
    if (JSON.stringify(activeCounts()) === JSON.stringify(expected)) break;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  return activeCounts();
}

describe('native worker supervisor', () => {
  let scratch;
  beforeAll(async () => { scratch = await mkdtemp(path.join(os.tmpdir(), 'creatorcrate-supervisor-')); });
  afterAll(async () => { await rm(scratch, { recursive: true, force: true }); });

  it('resolves the bundled worker path inside the repository native/bin directory', () => {
    const root = fileURLToPath(new URL('../', import.meta.url));
    expect(bundledWorkerPath('linux')).toBe(path.join(root, 'native', 'bin', 'creatorcrate-native-worker'));
    expect(bundledWorkerPath('win32')).toBe(path.join(root, 'native', 'bin', 'creatorcrate-native-worker.exe'));
  });

  it('reports ready only after a validated handshake, then pings and shuts down gracefully', async () => {
    const worker = await startFixture('normal');
    expect(worker.state).toBe('ready');
    expect(worker.identity).toEqual({
      protocol: WORKER_PROTOCOL.version, name: 'creatorcrate-native-worker', version: '0.0.0', target: 'fixture', profile: 'test',
    });
    expect(await worker.ping('one')).toMatchObject({ id: 1, payload: 'one' });
    expect(await worker.ping()).toMatchObject({ id: 2, payload: undefined });
    const pid = worker.pid;
    const exit = await worker.close();
    expect(exit).toEqual({ pid, code: 0, signal: null, escalation: 'none' });
    expect(worker.state).toBe('closed');
    expect(worker.exit).toEqual({ pid, code: 0, signal: null });
    expect(pidGone(pid)).toBe(true);
  });

  it('makes repeated shutdown safe and refuses requests afterwards', async () => {
    const worker = await startFixture('normal');
    const first = worker.close();
    const second = worker.close();
    expect(second).toBe(first);
    const exit = await first;
    expect(await worker.close()).toBe(exit);
    expectWorkerError(await rejectionOf(worker.ping('late')), 'closed');
  });

  it('rejects a missing executable without spawning', async () => {
    let spawned = false;
    const err = await rejectionOf(startNativeWorker({
      executable: path.join(scratch, 'absent-worker'), hooks: { spawned: () => { spawned = true; } },
    }));
    expectWorkerError(err, 'executable_missing');
    expect(err.message).toContain('absent-worker');
    expect(spawned).toBe(false);
  });

  it('rejects a directory as the executable', async () => {
    expectWorkerError(await rejectionOf(startNativeWorker({ executable: scratch })), 'executable_invalid');
  });

  it.skipIf(!POSIX)('rejects an executable without execute permission', async () => {
    const file = path.join(scratch, 'not-executable');
    await writeFile(file, '#!/bin/sh\nexit 0\n');
    await chmod(file, 0o644);
    expectWorkerError(await rejectionOf(startNativeWorker({ executable: file })), 'executable_not_executable');
  });

  it.skipIf(!POSIX)('reports an executable that the system cannot start', async () => {
    // The interpreter named on the first line does not exist, so exec fails.
    const file = path.join(scratch, 'missing-interpreter');
    await writeFile(file, '#!/nonexistent/creatorcrate-interpreter\n');
    await chmod(file, 0o755);
    const err = await rejectionOf(startNativeWorker({ executable: file, ...FAST }));
    expectWorkerError(err, 'spawn_failed');
    expect(err.cause.code).toBe('ENOENT');
    expect(err.exit).toMatchObject({ pid: undefined, code: null, signal: null });
  });

  it('reports an incorrect executable that exits before the handshake, with its stderr', async () => {
    // Node rejects the unknown --protocol-stdio option and exits.
    const err = await rejectionOf(startNativeWorker({ executable: process.execPath, ...FAST }));
    expectWorkerError(err, 'exited_before_handshake');
    expect(err.exit.code).not.toBe(0);
    expectTerminated(err);
    expect(err.diagnostics.stderr).toContain('--protocol-stdio');
  });

  it('reports a worker that fails before the handshake, with its exit status and stderr', async () => {
    const err = await rejectionOf(startFixture('exit-early'));
    expectWorkerError(err, 'exited_before_handshake');
    expect(err.message).toContain('exit status 3');
    expect(err.exit).toMatchObject({ code: 3, signal: null, escalation: 'none' });
    expect(err.diagnostics.stderr).toContain('failing before the handshake');
  });

  it('rejects an incompatible protocol version and an unexpected worker name', async () => {
    for (const mode of ['incompatible', 'wrong-name']) {
      const err = await rejectionOf(startFixture(mode));
      expectWorkerError(err, 'incompatible_worker');
      expect(err.cause.code).toBe('incompatible_protocol');
      expectTerminated(err);
    }
  });

  it('rejects an invalid or malformed handshake reply', async () => {
    for (const mode of ['echo-hello', 'not-json']) {
      const err = await rejectionOf(startFixture(mode));
      expectWorkerError(err, 'invalid_handshake');
      expect(err.cause.code).toBe('malformed_message');
      expectTerminated(err);
    }
  });

  it('times out a worker that never completes its handshake and terminates it', async () => {
    const started = performance.now();
    const err = await rejectionOf(startFixture('silent', { startupTimeoutMs: 300 }));
    expectWorkerError(err, 'startup_timeout');
    // The fixture ignores end of input, so termination needed a signal.
    expect(err.exit.escalation).toBe('SIGTERM');
    expectTerminated(err);
    expect(performance.now() - started).toBeLessThan(300 + FAST.gracefulExitTimeoutMs + FAST.terminateTimeoutMs + 1000);
  });

  it('rejects startup when an unsolicited message arrives in the same output as the handshake', async () => {
    let child;
    let baseline;
    const hooks = { spawned: (c) => { child = c; baseline = listenerCounts(c); } };
    const err = await rejectionOf(startFixture('hello-pong', { hooks }));
    expectWorkerError(err, 'unexpected_message');
    expect(err.message).toContain('"pong"');
    // The fixture exits at end of input, so termination needed no signal.
    expect(err.exit).toMatchObject({ code: 0, signal: null, escalation: 'none' });
    expectTerminated(err);
    expect(listenerCounts(child)).toEqual(baseline);
  });

  it('settles a pending ping when the worker exits unexpectedly', async () => {
    const worker = await startFixture('exit-on-ping');
    const err = await rejectionOf(worker.ping('doomed'));
    expectWorkerError(err, 'worker_exited');
    expect(err.message).toContain('exit status 4');
    expect(worker.state).toBe('failed');
    expect(worker.failure).toBe(err);
    expect(await worker.exited).toMatchObject({ code: 4, signal: null });
    expect(worker.diagnostics().stderr).toContain('exiting on ping');
    expectWorkerError(await rejectionOf(worker.ping('after')), 'not_connected');
    expect(await worker.close()).toMatchObject({ code: 4, escalation: 'none' });
  });

  it('detects a worker killed while idle', async () => {
    const worker = await startFixture('normal');
    process.kill(worker.pid, 'SIGKILL');
    const exit = await worker.exited;
    expect(exit.code !== null || exit.signal !== null).toBe(true);
    await expect.poll(() => worker.state).toBe('failed');
    expectWorkerError(worker.failure, 'worker_exited');
    expectWorkerError(await rejectionOf(worker.ping()), 'not_connected');
    await worker.close();
  });

  // On Windows a Node process cannot close its own stdio pipe handles, so the
  // fixture can produce these two conditions only on POSIX systems.
  it.skipIf(!POSIX)('detects closed output from a still-running worker and terminates it', async () => {
    const worker = await startFixture('close-stdout');
    const pid = worker.pid;
    expectWorkerError(await rejectionOf(worker.ping('x')), 'stream_closed');
    const exit = await worker.close();
    expect(exit.escalation).toBe('SIGTERM');
    expect(pidGone(pid)).toBe(true);
  });

  it.skipIf(!POSIX)('detects a broken input pipe', async () => {
    const worker = await startFixture('close-stdin');
    // Give the fixture time to close its end before writing.
    await new Promise((resolve) => setTimeout(resolve, 100));
    const err = await rejectionOf(worker.ping('x'));
    expectWorkerError(err, 'stream_error');
    expect((await worker.close()).escalation).toBe('SIGTERM');
  });

  it('fails the connection on an oversized or uncorrelated reply', async () => {
    for (const [mode, cause] of [['oversized', 'message_too_large'], ['wrong-id', 'correlation_mismatch']]) {
      const worker = await startFixture(mode);
      const err = await rejectionOf(worker.ping('x'));
      expectWorkerError(err, 'protocol_error');
      expect(err.cause.code).toBe(cause);
      const exit = await worker.close();
      expect(pidGone(exit.pid)).toBe(true);
    }
  });

  it('times out an unanswered ping and ends the connection', async () => {
    const worker = await startFixture('no-pong');
    const err = await rejectionOf(worker.ping('x', { timeoutMs: 200 }));
    expectWorkerError(err, 'request_timeout');
    expectWorkerError(await rejectionOf(worker.ping('y')), 'not_connected');
    // The fixture exits at end of input, so no signal was needed.
    expect(await worker.close()).toMatchObject({ code: 0, escalation: 'none' });
  });

  it('serves requests made while one is outstanding in order, and rejects an invalid one unsent without ending the connection', async () => {
    // A worker granting no correlated exchanges is served one exchange at a
    // time: later requests wait here, then follow in call order.
    const worker = await startFixture('normal');
    const first = worker.ping('first');
    const second = worker.ping('second');
    expect(await first).toMatchObject({ id: 1, payload: 'first' });
    expect(await second).toMatchObject({ id: 2, payload: 'second' });
    const invalid = await rejectionOf(worker.ping('\uD800'));
    expectWorkerError(invalid, 'invalid_request');
    expect(invalid.sent).toBe(false);
    expectWorkerError(await rejectionOf(worker.ping('x', { timeoutMs: 0 })), 'invalid_request');
    expect(worker.state).toBe('ready');
    expect(await worker.ping('still')).toMatchObject({ id: 3, payload: 'still' });
    expect(worker.communication()).toMatchObject({ correlated: false, outstanding: 0, peaks: { ordinary: 1 } });
    await worker.close();
  });

  it('settles a pending ping when the connection is closed', async () => {
    const worker = await startFixture('no-pong', { requestTimeoutMs: 60_000 });
    const pending = worker.ping('x');
    const closing = worker.close();
    expectWorkerError(await rejectionOf(pending), 'closed');
    expect(await closing).toMatchObject({ code: 0, escalation: 'none' });
  });

  it('escalates when the worker ignores end of input', async () => {
    const worker = await startFixture('ignore-eof');
    const exit = await worker.close();
    expect(exit.escalation).toBe('SIGTERM');
    expect(exit.signal ?? exit.code).not.toBe(0);
    expect(pidGone(exit.pid)).toBe(true);
  });

  it('escalates to SIGKILL when the worker also ignores SIGTERM', async () => {
    const worker = await startFixture('ignore-term');
    const exit = await worker.close();
    // Windows has no catchable SIGTERM: the first termination request ends the process.
    expect(exit.escalation).toBe(POSIX ? 'SIGKILL' : 'SIGTERM');
    if (POSIX) expect(exit.signal).toBe('SIGKILL');
    expect(pidGone(exit.pid)).toBe(true);
  });

  it('ends its graceful wait early enough that a close deadline bounds the escalation', async () => {
    const worker = await startFixture('ignore-eof', { gracefulExitTimeoutMs: 5000 });
    expect(worker.terminationReserveMs).toBe(FAST.terminateTimeoutMs + FAST.killTimeoutMs);
    const began = performance.now();
    const deadline = began + worker.terminationReserveMs + 600;
    expect(await rejectionOf(worker.close({ deadline: Number.NaN }))).toBeInstanceOf(TypeError);
    const exit = await worker.close({ deadline });
    const elapsed = performance.now() - began;
    expect(exit.escalation).toBe('SIGTERM');
    expect(elapsed).toBeGreaterThanOrEqual(550);
    expect(elapsed).toBeLessThan(deadline - began);
    expect(pidGone(exit.pid)).toBe(true);
  });

  it('fences a database against another session until the exit of the one using it is confirmed', async () => {
    const database = path.join(scratch, 'fenced.db');
    const options = {
      qualifyJobs: {
        inputRoot: path.join(scratch, 'in'),
        workspaceRoot: path.join(scratch, 'work'),
        database: { path: database, generation: '0123456789abcdef0123456789abcdef' },
        recovery: { projectsRoot: path.join(scratch, 'projects'), nativeRoot: path.join(scratch, 'native'), rootLabel: 'project' },
      },
    };
    const first = await startFixture('jobs-recovery', options);
    let released = false;
    nativeDatabaseReleased(database).then(() => { released = true; });
    expectWorkerError(await rejectionOf(startFixture('jobs-recovery', options)), 'database_unreleased');
    await new Promise((resolve) => { setTimeout(resolve, 20); });
    expect(released).toBe(false);
    await first.close();
    await nativeDatabaseReleased(database);
    expect(released).toBe(true);
    const second = await startFixture('jobs-recovery', options);
    expect(second.state).toBe('ready');
    await second.close();
  });

  // Controlled exit confirmation (the child's kill() disabled), the real
  // process and lifecycle otherwise: an unconfirmed termination releases no
  // database authority; only the process's observed exit does.
  it('releases no database authority while the exit of the worker using it is unconfirmed', async () => {
    const database = path.join(scratch, 'unconfirmed.db');
    const options = {
      qualifyJobs: {
        inputRoot: path.join(scratch, 'in'),
        workspaceRoot: path.join(scratch, 'work'),
        database: { path: database, generation: '0123456789abcdef0123456789abcdef' },
        recovery: { projectsRoot: path.join(scratch, 'projects'), nativeRoot: path.join(scratch, 'native'), rootLabel: 'project' },
      },
      hooks: { spawned: (c) => { c.kill = () => true; } },
      gracefulExitTimeoutMs: 100,
      terminateTimeoutMs: 100,
      killTimeoutMs: 100,
    };
    const worker = await startFixture('jobs-recovery-silent', options);
    const pid = worker.pid;
    let released = false;
    nativeDatabaseReleased(database).then(() => { released = true; });
    expectWorkerError(await rejectionOf(worker.close()), 'termination_unconfirmed');
    expect(worker.exit).toBeNull();
    expect(pidGone(pid)).toBe(false);
    await new Promise((resolve) => { setTimeout(resolve, 50); });
    expect(released).toBe(false);
    const { hooks: _, ...unhooked } = options;
    expectWorkerError(await rejectionOf(startFixture('jobs-recovery', unhooked)), 'database_unreleased');
    process.kill(pid, 'SIGKILL');
    await worker.exited;
    await nativeDatabaseReleased(database);
    expect(released).toBe(true);
    expect((await worker.close()).lateExit).toBe(true);
  });

  // Disabling the child's kill() makes every termination request a no-op, so
  // exit is deterministically unconfirmed until the test kills the process.
  it('reports unconfirmed termination, then releases the connection when the worker exits late', async () => {
    const before = await settledActiveCounts({ ...activeCounts(), ProcessWrap: 0, Timeout: 0 });
    let child;
    let baseline;
    const hooks = { spawned: (c) => { child = c; baseline = listenerCounts(c); c.kill = () => true; } };
    const worker = await startFixture('ignore-eof', {
      hooks, gracefulExitTimeoutMs: 100, terminateTimeoutMs: 100, killTimeoutMs: 100,
    });
    const pid = worker.pid;
    const first = worker.close();
    expect(worker.close()).toBe(first);
    const unconfirmed = await rejectionOf(first);
    expectWorkerError(unconfirmed, 'termination_unconfirmed');
    expect(worker.exit).toBeNull();
    expect(pidGone(pid)).toBe(false);
    // Until the process is seen to exit, shutdown still cannot be confirmed.
    expect(await rejectionOf(worker.close())).toBe(unconfirmed);
    expect(listenerCounts(child)).not.toEqual(baseline);

    process.kill(pid, 'SIGKILL');
    const exit = await worker.exited;
    const late = await worker.close();
    expect(late).toEqual({ pid, code: exit.code, signal: exit.signal, escalation: 'SIGKILL', lateExit: true });
    expect(await worker.close()).toBe(late);
    expect(await rejectionOf(first)).toBe(unconfirmed);
    expect(worker.state).toBe('closed');
    expect(pidGone(pid)).toBe(true);
    expect(listenerCounts(child)).toEqual(baseline);
    expect(await settledActiveCounts(before)).toEqual(before);
  });

  // An observer registered before shutdown is notified of the exit before
  // anything the supervisor chains on `exited` later, so the late-exit result
  // must already be published when the exit is.
  it('reports the late exit to a close() made by an exit observer registered before shutdown', async () => {
    const before = await settledActiveCounts({ ...activeCounts(), ProcessWrap: 0, Timeout: 0 });
    let child;
    let baseline;
    const hooks = { spawned: (c) => { child = c; baseline = listenerCounts(c); c.kill = () => true; } };
    const worker = await startFixture('ignore-eof', {
      hooks, gracefulExitTimeoutMs: 100, terminateTimeoutMs: 100, killTimeoutMs: 100,
    });
    const pid = worker.pid;
    const observed = worker.exited.then((exit) => ({ exit, closing: worker.close() }));

    const first = worker.close();
    const unconfirmed = await rejectionOf(first);
    expectWorkerError(unconfirmed, 'termination_unconfirmed');
    expect(await rejectionOf(worker.close())).toBe(unconfirmed);
    expect(pidGone(pid)).toBe(false);

    process.kill(pid, 'SIGKILL');
    const { exit, closing } = await observed;
    expect(exit).toBe(worker.exit);
    expect(exit.pid).toBe(pid);
    if (POSIX) expect(exit.signal).toBe('SIGKILL');
    const late = await closing;
    expect(late).toEqual({ pid, code: exit.code, signal: exit.signal, escalation: 'SIGKILL', lateExit: true });
    expect(await worker.close()).toBe(late);
    expect(await rejectionOf(first)).toBe(unconfirmed);
    expect(worker.state).toBe('closed');
    expect(pidGone(pid)).toBe(true);
    expect(listenerCounts(child)).toEqual(baseline);
    for (const stream of [child.stdin, child.stdout, child.stderr]) expect(stream.destroyed).toBe(true);
    expect(await settledActiveCounts(before)).toEqual(before);
  });

  it('keeps only a bounded stderr tail', async () => {
    const worker = await startFixture('stderr-flood', { stderrLimitBytes: 4096 });
    await worker.close();
    const diagnostics = worker.diagnostics();
    expect(diagnostics.stderrBytes).toBe(1024 * 256);
    expect(diagnostics.stderrTruncated).toBe(true);
    expect(Buffer.byteLength(diagnostics.stderr)).toBe(4096);
  });

  it('removes its listeners and timers after shutdown and after a failed startup', async () => {
    for (const mode of ['normal', 'silent']) {
      // Earlier tests' child handles may still be closing.
      const before = await settledActiveCounts({ ...activeCounts(), ProcessWrap: 0, Timeout: 0 });
      let child;
      let baseline;
      const hooks = { spawned: (c) => { child = c; baseline = listenerCounts(c); } };
      if (mode === 'normal') {
        const worker = await startFixture(mode, { hooks });
        await worker.ping('x');
        await worker.close();
      } else {
        await rejectionOf(startFixture(mode, { hooks, startupTimeoutMs: 200 }));
      }
      expect(listenerCounts(child)).toEqual(baseline);
      expect(await settledActiveCounts(before)).toEqual(before);
    }
  });

  it('validates its limits', async () => {
    await expect(startNativeWorker({ stderrLimitBytes: 1.5 })).rejects.toThrow(TypeError);
  });

  it('detects TimeoutOverflowWarning, for the timeout checks below', async () => {
    const warnings = await timeoutOverflowWarnings(() => clearTimeout(setTimeout(() => {}, MAX_TIMEOUT_MS + 1)));
    expect(warnings).toHaveLength(1);
  });

  it('rejects timeouts outside 1 to 2147483647 ms before starting a worker', async () => {
    let spawned = false;
    const hooks = { spawned: () => { spawned = true; } };
    const warnings = await timeoutOverflowWarnings(async () => {
      for (const name of TIMEOUT_OPTIONS) {
        for (const value of INVALID_TIMEOUTS) {
          const err = await rejectionOf(startFixture('normal', { hooks, [name]: value }));
          expect(err, `${name}: ${String(value)}`).toBeInstanceOf(TypeError);
          expect(err.message).toBe(`${name} must be an integer number of milliseconds from 1 to ${MAX_TIMEOUT_MS}`);
        }
      }
    });
    expect(spawned).toBe(false);
    expect(warnings).toEqual([]);
  });

  it('rejects an invalid ping timeout without sending the ping or ending the connection', async () => {
    const worker = await startFixture('normal');
    const warnings = await timeoutOverflowWarnings(async () => {
      for (const value of INVALID_TIMEOUTS) {
        const err = await rejectionOf(worker.ping('x', { timeoutMs: value }));
        expectWorkerError(err, 'invalid_request');
        expect(err.cause).toBeInstanceOf(TypeError);
      }
    });
    expect(warnings).toEqual([]);
    expect(worker.state).toBe('ready');
    // No invalid ping was sent, so the next one still carries id 1.
    expect(await worker.ping('valid')).toMatchObject({ id: 1, payload: 'valid' });
    await worker.close();
  });

  it('accepts the timeout boundaries 1 and 2147483647 ms for startup, pings and shutdown', async () => {
    const max = Object.fromEntries(TIMEOUT_OPTIONS.map((name) => [name, MAX_TIMEOUT_MS]));
    const warnings = await timeoutOverflowWarnings(async () => {
      // A 1 ms deadline is a real deadline, which no spawned worker meets.
      const err = await rejectionOf(startFixture('normal', { startupTimeoutMs: 1 }));
      expectWorkerError(err, 'startup_timeout');
      expectTerminated(err);

      const worker = await startFixture('normal', max);
      expect(await worker.ping('max', { timeoutMs: MAX_TIMEOUT_MS })).toMatchObject({ payload: 'max' });
      expect(await worker.close()).toMatchObject({ code: 0, escalation: 'none' });

      const quick = await startFixture('normal');
      const reply = await quick.ping('quick', { timeoutMs: 1 }).catch((pingError) => pingError);
      if (reply instanceof Error) expectWorkerError(reply, 'request_timeout');
      else expect(reply.payload).toBe('quick');
      await quick.close();

      // 1 ms graceful and SIGTERM waits, with the longest SIGKILL wait.
      const stubborn = await startFixture('ignore-term', {
        gracefulExitTimeoutMs: 1, terminateTimeoutMs: 1, killTimeoutMs: MAX_TIMEOUT_MS,
      });
      const exit = await stubborn.close();
      expect(['SIGTERM', 'SIGKILL']).toContain(exit.escalation);
      expect(pidGone(exit.pid)).toBe(true);
    });
    expect(warnings).toEqual([]);
  });
});

// The successful qualification run needs the real worker and is in
// tests/native-worker-supervisor-process.test.js.
describe('native worker qualification entry point failures', () => {
  function runQualify(args, entry = QUALIFY) {
    return new Promise((resolve) => {
      execFile(process.execPath, [entry, ...args], { encoding: 'utf8' }, (err, stdout, stderr) => {
        resolve({ status: err ? err.code : 0, stdout, stderr });
      });
    });
  }

  it('fails for a missing worker', async () => {
    const result = await runQualify(['--worker', path.join(os.tmpdir(), 'creatorcrate-absent-native-worker')]);
    expect(result.status).toBe(1);
    expect(result.stdout).toContain('error: executable_missing');
    expect(result.stdout.trim().split('\n').at(-1)).toBe('RESULT: FAIL');
  });

  it('fails for an executable that is not the worker', async () => {
    const result = await runQualify(['--worker', process.execPath]);
    expect(result.status).toBe(1);
    expect(result.stdout).toContain('error: exited_before_handshake');
    expect(result.stdout).toContain('worker exit: status');
    expect(result.stdout).toContain('--protocol-stdio');
    expect(result.stdout.trim().split('\n').at(-1)).toBe('RESULT: FAIL');
  });

  it('does not run qualification when imported', async () => {
    const script = `const m = await import(${JSON.stringify(pathToFileURL(QUALIFY).href)}); console.log(typeof m.qualifyWorker);`;
    const result = await new Promise((resolve) => {
      execFile(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }, (err, stdout, stderr) => {
        resolve({ status: err ? err.code : 0, stdout, stderr });
      });
    });
    expect(result).toEqual({ status: 0, stdout: 'function\n', stderr: '' });
  });

  it('runs the same entry point when invoked through a symbolic link', async (context) => {
    const dir = await mkdtemp(path.join(os.tmpdir(), 'creatorcrate-qualify-link-'));
    try {
      const link = path.join(dir, 'qualify-worker.js');
      try {
        await symlink(QUALIFY, link, 'file');
      } catch (err) {
        // Windows allows symbolic links only with Developer Mode or elevation.
        if (err.code === 'EPERM') context.skip();
        throw err;
      }
      const usage = await runQualify(['--worker'], link);
      expect(usage.status).toBe(2);
      expect(usage.stdout).toBe('');
      expect(usage.stderr).toMatch(/^usage: /);

      const missing = await runQualify(['--worker', path.join(dir, 'absent-native-worker')], link);
      expect(missing.status).toBe(1);
      expect(missing.stdout).toContain('error: executable_missing');
      expect(missing.stdout.trim().split('\n').at(-1)).toBe('RESULT: FAIL');

      const notWorker = await runQualify(['--worker', process.execPath], link);
      expect(notWorker.status).toBe(1);
      expect(notWorker.stdout).toContain('error: exited_before_handshake');
      expect(notWorker.stdout.trim().split('\n').at(-1)).toBe('RESULT: FAIL');
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  it('rejects unexpected arguments as a usage error', async () => {
    for (const args of [['--worker'], ['extra'], ['--worker', 'a', 'b'], ['--staging'], ['--bytes', '1'],
      ['--staging', 'd', '--bytes', '0'], ['--staging', 'd', '--bytes', '1k'], ['--staging', 'd', '--staging', 'e'],
      ['--archive', 'd', '--staging', 'e'], ['--entries', '2'], ['--staging', 'd', '--entries', '2'],
      ['--archive', 'd', '--entries', '0'], ['--archive', 'd', '--entries', '1001'], ['--archive']]) {
      const result = await runQualify(args);
      expect(result.status).toBe(2);
      expect(result.stdout).toBe('');
      expect(result.stderr).toMatch(/^usage: /);
    }
  });
});

describe('native worker supervisor job requests', () => {
  const submitFields = { submission: 1, job: { kind: 'stage_file', project: 'p', input: 'a.bin' } };
  // The fixture never opens these; only the real worker binds its roots.
  const roots = { inputRoot: '/fixture/in', workspaceRoot: '/fixture/work' };

  it('starts the job composition and relays job requests after the capability is granted', async () => {
    let spawnargs;
    const worker = await startFixture('jobs', { qualifyJobs: roots, hooks: { spawned: (child) => { spawnargs = child.spawnargs; } } });
    expect(spawnargs.slice(-4)).toEqual(['--protocol-stdio', '--qualify-jobs', '/fixture/in', '/fixture/work']);
    expect(worker.jobs).toBe(true);
    expect(worker.identity.capabilities).toEqual(['jobs']);

    const reply = await worker.jobRequest('job_submit', submitFields);
    expect(reply).toMatchObject({ job_id: 1, state: 'queued', stop_requested: false });
    expect(reply).not.toHaveProperty('type');
    expect(reply).not.toHaveProperty('id');
    expect(await worker.jobRequest('engine_query')).toMatchObject({ admission: 'open', settled: true });

    // A worker rejection answers only that request.
    const rejected = await rejectionOf(worker.jobRequest('job_query', { job_id: 404 }));
    expect(rejected).toBeInstanceOf(WorkerErrorResponse);
    expect(rejected.code).toBe('unknown_job');
    expect(worker.state).toBe('ready');
    expect(await worker.ping('after')).toMatchObject({ payload: 'after' });

    expectWorkerError(await rejectionOf(worker.jobRequest('frobnicate')), 'invalid_request');
    expect(await worker.close()).toMatchObject({ code: 0, escalation: 'none' });
    expectWorkerError(await rejectionOf(worker.jobRequest('engine_query')), 'closed');
  });

  it('keeps one exchange outstanding across pings and job requests when correlated exchanges are not granted', async () => {
    const worker = await startFixture('jobs', { qualifyJobs: roots });
    // Asked for, but this stand-in grants only `jobs`.
    expect(worker.identity.capabilities).toEqual(['jobs']);
    expect(worker.correlated).toBe(false);
    const answers = [worker.jobRequest('engine_query'), worker.ping('second'), worker.jobRequest('engine_query')];
    const [first, ping, third] = await Promise.all(answers);
    expect(first.admission).toBe('open');
    expect(ping).toMatchObject({ id: 2, payload: 'second' });
    expect(third.admission).toBe('open');
    expect(worker.communication().peaks).toMatchObject({ ordinary: 1, bulk: 0, control: 0, retirement: 0 });
    await worker.close();
  });

  it('refuses job requests on an ordinary protocol session', async () => {
    let spawnargs;
    const worker = await startFixture('normal', { hooks: { spawned: (child) => { spawnargs = child.spawnargs; } } });
    expect(spawnargs.at(-1)).toBe('--protocol-stdio');
    expect(worker.jobs).toBe(false);
    expect(worker.identity).not.toHaveProperty('capabilities');
    expectWorkerError(await rejectionOf(worker.jobRequest('engine_query')), 'capability_unavailable');
    expect(worker.state).toBe('ready');
    expect(await worker.ping('still')).toMatchObject({ payload: 'still' });
    await worker.close();
  });

  it('fails startup and terminates the worker when the job capability is withheld', async () => {
    const err = await rejectionOf(startFixture('jobs-denied', { qualifyJobs: roots }));
    expectWorkerError(err, 'capability_unavailable');
    expect(err.exit).toMatchObject({ code: 0, escalation: 'none' });
    expect(pidGone(err.exit.pid)).toBe(true);
    for (const qualifyJobs of ['yes', true, null, {}, { inputRoot: '/in' }, { inputRoot: '/in', workspaceRoot: '' }]) {
      await expect(startFixture('jobs', { qualifyJobs })).rejects.toThrow(TypeError);
    }
  });

  it('adds the fixed codec to the job composition only when asked', async () => {
    const started = async (codec) => {
      let spawnargs;
      const worker = await startFixture('jobs', {
        qualifyJobs: { ...roots, codec }, hooks: { spawned: (child) => { spawnargs = child.spawnargs; } },
      });
      await worker.close();
      return spawnargs;
    };
    // This process's own Node.js runs the adapter next to the supervisor.
    expect((await started(true)).slice(-7)).toEqual([
      '--protocol-stdio', '--qualify-jobs', '/fixture/in', '/fixture/work', '--codec', process.execPath, CODEC_ADAPTER,
    ]);
    expect(CODEC_ADAPTER).toBe(fileURLToPath(new URL('../src/native/codec-adapter.js', import.meta.url)));
    const explicit = { node: path.resolve('/opt/node'), adapter: path.resolve('/opt/adapter.js') };
    expect((await started(explicit)).slice(-3)).toEqual(['--codec', explicit.node, explicit.adapter]);
    expect((await started(false)).slice(-4)).toEqual(['--protocol-stdio', '--qualify-jobs', '/fixture/in', '/fixture/work']);
    for (const codec of ['yes', null, {}, { node: 'node', adapter: '/a.js' }, { node: '/node', adapter: 'a.js' }]) {
      await expect(startFixture('jobs', { qualifyJobs: { ...roots, codec } })).rejects.toThrow(TypeError);
    }
  });

  it('passes the database and its generation last, after any codec', async () => {
    const database = { path: path.resolve('/fixture/app.db'), generation: '0123456789abcdef0123456789abcdef' };
    let spawnargs;
    const worker = await startFixture('jobs', {
      qualifyJobs: { ...roots, codec: true, database }, hooks: { spawned: (child) => { spawnargs = child.spawnargs; } },
    });
    await worker.close();
    expect(spawnargs.slice(-6)).toEqual(['--codec', process.execPath, CODEC_ADAPTER, '--database', database.path, database.generation]);
    for (const invalid of [null, 'app.db', { path: 'app.db', generation: database.generation },
      { path: database.path }, { path: database.path, generation: database.generation.toUpperCase() }]) {
      await expect(startFixture('jobs', { qualifyJobs: { ...roots, database: invalid } })).rejects.toThrow(TypeError);
    }
  });

  it('adds the recovery composition after the database and requires its capability', async () => {
    const database = { path: path.resolve('/fixture/app.db'), generation: '0123456789abcdef0123456789abcdef' };
    const recovery = { projectsRoot: path.resolve('/fixture/projects'), nativeRoot: path.resolve('/fixture/native'), rootLabel: 'project' };
    let spawnargs;
    const worker = await startFixture('jobs-recovery', {
      qualifyJobs: { ...roots, database, recovery }, hooks: { spawned: (child) => { spawnargs = child.spawnargs; } },
    });
    expect(spawnargs.slice(-7)).toEqual([
      '--database', database.path, database.generation, '--recovery', recovery.projectsRoot, recovery.nativeRoot, 'project',
    ]);
    expect(worker.recovery).toBe(true);
    expect(worker.identity.capabilities).toEqual(['jobs', 'recovery']);
    // A records-only read is accepted, then retrieved by its number.
    const accepted = '{"type":"read","id":$ID,"read_id":1,"state":"pending"}';
    expect(await worker.jobRequest('recovery_view', { scope: {}, reply: accepted })).toEqual({ read_id: 1, state: 'pending' });
    const page = '{"type":"read","id":$ID,"read_id":1,"state":"completed","result":{"type":"recovery_view","page":{"processing_restricted":false,"unadopted_legacy":{"groups":0,"files":0,"gated":false},"entries":[],"next":null}}}';
    expect((await worker.jobRequest('read_query', { read_id: 1, reply: page })).result)
      .toEqual({ type: 'recovery_view', page: { processing_restricted: false, unadopted_legacy: { groups: 0, files: 0, gated: false }, entries: [], next: null } });
    await worker.close();

    // A job session without the recovery composition never sends recovery requests.
    const plain = await startFixture('jobs', { qualifyJobs: roots });
    expect(plain.recovery).toBe(false);
    expectWorkerError(await rejectionOf(plain.jobRequest('recovery_view', { scope: {} })), 'capability_unavailable');
    expect(plain.state).toBe('ready');
    await plain.close();

    const err = await rejectionOf(startFixture('jobs', { qualifyJobs: { ...roots, database, recovery } }));
    expectWorkerError(err, 'capability_unavailable');
    expect(pidGone(err.exit.pid)).toBe(true);
    for (const invalid of [null, {}, { ...recovery, projectsRoot: 'projects' }, { ...recovery, nativeRoot: undefined },
      { ...recovery, rootLabel: 'Project' }, { ...recovery, rootLabel: '' }]) {
      await expect(startFixture('jobs-recovery', { qualifyJobs: { ...roots, database, recovery: invalid } })).rejects.toThrow(TypeError);
    }
    // Recovery needs the database and is not composed with the codec.
    await expect(startFixture('jobs-recovery', { qualifyJobs: { ...roots, recovery } })).rejects.toThrow(TypeError);
    await expect(startFixture('jobs-recovery', { qualifyJobs: { ...roots, codec: true, database, recovery } })).rejects.toThrow(TypeError);
  });

  it('starts the production composition with its fixed codec and requires the job and recovery capabilities', async () => {
    const production = {
      database: { path: path.resolve('/fixture/app.db'), generation: '0123456789abcdef0123456789abcdef' },
      projectsRoot: path.resolve('/fixture/projects'),
    };
    let spawnargs;
    const worker = await startFixture('jobs-recovery', { production, hooks: { spawned: (child) => { spawnargs = child.spawnargs; } } });
    expect(spawnargs.slice(-7)).toEqual([
      '--protocol-stdio', '--production', production.database.path, production.database.generation,
      production.projectsRoot, process.execPath, CODEC_ADAPTER,
    ]);
    expect(worker.jobs).toBe(true);
    expect(worker.recovery).toBe(true);
    await worker.close();

    const err = await rejectionOf(startFixture('jobs', { production }));
    expectWorkerError(err, 'capability_unavailable');
    expect(pidGone(err.exit.pid)).toBe(true);
    for (const invalid of [true, null, {}, { ...production, projectsRoot: 'projects' }, { ...production, database: undefined },
      { ...production, codec: { node: 'node', adapter: '/a.js' } }]) {
      await expect(startFixture('jobs-recovery', { production: invalid })).rejects.toThrow(TypeError);
    }
    // Production and the qualification job composition are exclusive.
    await expect(startFixture('jobs-recovery', { production, qualifyJobs: roots })).rejects.toThrow(TypeError);
  });

  it('ends the connection on a recovery reply outside its contract', async () => {
    const digest = 'a'.repeat(32);
    const cases = [
      ['recovery_view', {}, '{"type":"recovery_view","id":$ID,"page":{"entries":[]}}'],
      ['recovery_view', {}, '{"type":"job","id":$ID}'],
      // Protocol 3 never answers a records-only read at once.
      ['recovery_obligations', { operation_id: 'x', decision: 'keep' },
        `{"type":"recovery_obligations","id":$ID,"operation_id":"x","decision":"keep","digest":"${digest}","total":0,"offset":0,"obligations":[],"next":null}`],
      ['recovery_obligations', { operation_id: 'x', decision: 'keep' },
        '{"type":"read","id":$ID,"read_id":1,"state":"completed","result":{}}'],
      ['read_query', { read_id: 1 }, '{"type":"read","id":$ID,"read_id":2,"state":"pending"}'],
      ['read_query', { read_id: 1 }, '{"type":"read","id":$ID,"read_id":1,"state":"failed"}'],
      ['read_release', { read_id: 1 }, '{"type":"read","id":$ID,"read_id":1,"state":"pending"}'],
      ['recovery_result', { job_id: 2 },
        '{"type":"recovery_result","id":$ID,"job_id":3,"request":{"items":0,"accepted":0},"offset":0,"items":[],"accepted":[],"next":null}'],
      ['job_query', { job_id: 1 }, `{"type":"job","id":$ID,"job_id":1,"state":"running",${jobFields},"result":{"status":"checked"}}`],
    ];
    for (const [type, fields, reply] of cases) {
      const worker = await startFixture('jobs-recovery', {
        qualifyJobs: { ...roots, database: { path: path.resolve('/fixture/app.db'), generation: digest },
          recovery: { projectsRoot: path.resolve('/p'), nativeRoot: path.resolve('/n'), rootLabel: 'project' } },
      });
      expectWorkerError(await rejectionOf(worker.jobRequest(type, { ...fields, reply })), 'protocol_error');
      expect(worker.state, reply).toBe('failed');
      expect(await worker.close()).toMatchObject({ code: 0 });
    }
  });

  it('ends the connection on an uncorrelated job reply', async () => {
    const worker = await startFixture('jobs-wrong-id', { qualifyJobs: roots });
    expectWorkerError(await rejectionOf(worker.jobRequest('job_query', { job_id: 1 })), 'protocol_error');
    expect(worker.state).toBe('failed');
    expect(await worker.close()).toMatchObject({ code: 0 });
  });

  const jobFields = '"kind":"stage_file","project":"p","stop_requested":false,"progress":{"completed":0,"total":1}';
  const jobReply = (jobId, state = 'queued') => `{"type":"job","id":$ID,"job_id":${jobId},"state":"${state}",${jobFields}}`;

  it('ends the connection on a malformed, mistyped or uncorrelated job reply', async () => {
    const cases = [
      ['job_query', jobReply('9007199254740990.5')],
      ['job_query', jobReply('1.0')],
      ['job_query', jobReply('1e0')],
      ['job_query', jobReply('9007199254740992')],
      ['job_query', jobReply('0')],
      ['job_query', jobReply('1', 'paused')],
      ['job_query', '{"type":"job","id":$ID,"job_id":1,"state":"queued"}'],
      ['job_query', jobReply('2')],
      ['job_submit', jobReply('1', 'succeeded')],
      ['job_query', '{"type":"engine","id":$ID,"admission":"open","queued":0,"running":0,"stopping":0,"retained":0,"settled":true}'],
      ['engine_query', '{"type":"engine","id":$ID,"admission":"open","queued":1,"running":0,"stopping":0,"retained":0,"settled":true}'],
      ['job_query', '{"type":"error","id":null,"code":"unknown_job","message":"m"}'],
      ['job_query', '{"type":"error","id":99,"code":"unknown_job","message":"m"}'],
    ];
    for (const [type, reply] of cases) {
      const worker = await startFixture('jobs', { qualifyJobs: roots });
      const err = await rejectionOf(worker.jobRequest(type, { job_id: 1, reply }));
      expectWorkerError(err, 'protocol_error');
      expect(err.cause).not.toBeInstanceOf(WorkerErrorResponse);
      expect(worker.state, reply).toBe('failed');
      expectWorkerError(await rejectionOf(worker.ping('after')), 'not_connected');
      expect(await worker.close()).toMatchObject({ code: 0 });
    }
  });

  it('rejects only the affected request on a correlated worker rejection', async () => {
    const worker = await startFixture('jobs', { qualifyJobs: roots });
    const reply = '{"type":"error","id":$ID,"code":"duplicate_submission","message":"m","job_id":1}';
    const rejected = await rejectionOf(worker.jobRequest('job_submit', { ...submitFields, reply }));
    expect(rejected).toBeInstanceOf(WorkerErrorResponse);
    expect(rejected).toMatchObject({ code: 'duplicate_submission', id: 1 });
    expect(rejected).not.toHaveProperty('jobId');
    expect(worker.state).toBe('ready');
    expect(await worker.jobRequest('job_query', { job_id: 1, reply: jobReply('1', 'running') })).toMatchObject({ state: 'running' });
    expect(await worker.ping('after')).toMatchObject({ payload: 'after' });
    await worker.close();
  });
});
