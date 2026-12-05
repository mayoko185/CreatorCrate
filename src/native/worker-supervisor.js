// Connection and process-lifetime supervision for the bundled Rust worker
// (native/). It only starts the worker in its private protocol mode, validates
// the handshake, carries the qualification ping and, in the job-qualification
// and production compositions, job requests, detects failure, keeps a bounded
// stderr tail and shuts the process down with verified exit. Native job
// admission, scheduling, lifecycle, gates, cancellation and outcomes belong to
// the worker: this module relays one request at a time and keeps no job
// state. Nothing in production starts it; see src/native/qualify-worker.js,
// src/native/processing-client.js and src/native/recovery.js.
//
// There are deliberately no retries, restarts, heartbeats or request queues:
// any connection failure ends the connection and terminates the process.

import { spawn } from 'node:child_process';
import { constants as fsConstants } from 'node:fs';
import { access, stat } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  FrameDecoder, JOB_CAPABILITY, RECOVERY_CAPABILITY, RECOVERY_REQUESTS, WorkerErrorResponse,
  encodeFrame, helloMessage, jobRequestMessage, pingMessage, readHelloReply, readJobReply, readPingReply,
} from './worker-protocol.js';

const PROTOCOL_FLAG = '--protocol-stdio';
// Selects the worker's explicit job-qualification composition; followed by the
// input root and the workspace root it authorizes.
const JOBS_FLAG = '--qualify-jobs';
// Follows the job roots, with the Node.js executable and the codec adapter
// script the worker may run as its fixed codec.
const CODEC_FLAG = '--codec';
// Follows the job roots and any codec, with the database path and the database
// generation the session is started for.
const DATABASE_FLAG = '--database';
// Follows the database, with the projects root, the native workspace area and
// the root label of project directories the recovery capability is granted.
const RECOVERY_FLAG = '--recovery';
// Selects the worker's production composition, followed by the database path,
// its generation, the projects root, the Node.js executable and the codec
// adapter script.
const PRODUCTION_FLAG = '--production';
const GENERATION_PATTERN = /^[0-9a-f]{32}$/;
// As `native_operations.root_label` admits it.
const ROOT_LABEL_PATTERN = /^[a-z][a-z0-9._-]{0,63}$/;
const REPOSITORY_ROOT = fileURLToPath(new URL('../../', import.meta.url));
export const CODEC_ADAPTER = fileURLToPath(new URL('./codec-adapter.js', import.meta.url));

export const NATIVE_WORKER_DEFAULTS = Object.freeze({
  startupTimeoutMs: 5000,
  requestTimeoutMs: 5000,
  gracefulExitTimeoutMs: 2000,
  terminateTimeoutMs: 2000,
  killTimeoutMs: 2000,
  stderrLimitBytes: 16 * 1024,
});

// After the process exits or its output closes, the other half of that event
// and any final frame (such as an error explaining the exit) usually follow
// within the same few ticks. Waiting briefly classifies the failure correctly.
const DRAIN_MS = 250;

// The Docker image installs the worker at /app/native/bin; a direct install
// places it at the same path relative to the repository.
export function bundledWorkerPath(platform = process.platform) {
  const name = platform === 'win32' ? 'creatorcrate-native-worker.exe' : 'creatorcrate-native-worker';
  return path.join(REPOSITORY_ROOT, 'native', 'bin', name);
}

export class NativeWorkerError extends Error {
  constructor(code, message, { cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeWorkerError';
    this.code = code;
  }
}

function describeExit({ code, signal }) {
  if (signal) return `signal ${signal}`;
  return code === null ? 'no exit status' : `exit status ${code}`;
}

// Node clamps a timer delay above 2^31 - 1 ms to 1 ms (with a
// TimeoutOverflowWarning), so a larger deadline would expire almost at once.
const MAX_TIMEOUT_MS = 2 ** 31 - 1;

function timeoutMs(name, value) {
  if (!Number.isInteger(value) || value < 1 || value > MAX_TIMEOUT_MS) {
    throw new TypeError(`${name} must be an integer number of milliseconds from 1 to ${MAX_TIMEOUT_MS}`);
  }
  return value;
}

// Resolves to a race-free boolean: true if `promise` settled within `ms`.
function settlesWithin(promise, ms) {
  let timer;
  return Promise.race([
    promise.then(() => true),
    new Promise((resolve) => { timer = setTimeout(resolve, ms, false); }),
  ]).finally(() => clearTimeout(timer));
}

// Checked before spawning so the common deployment mistakes get specific
// errors; spawn failures are still handled because the file can change.
async function resolveExecutable(executable) {
  const resolved = path.resolve(executable ?? bundledWorkerPath());
  let info;
  try {
    info = await stat(resolved);
  } catch (err) {
    if (err.code === 'ENOENT' || err.code === 'ENOTDIR') {
      throw new NativeWorkerError('executable_missing', `native worker executable not found: ${resolved}`, { cause: err });
    }
    throw new NativeWorkerError('executable_invalid', `native worker executable ${resolved} cannot be inspected: ${err.message}`, { cause: err });
  }
  if (!info.isFile()) {
    throw new NativeWorkerError('executable_invalid', `native worker executable ${resolved} is not a regular file`);
  }
  if (process.platform !== 'win32') {
    try {
      await access(resolved, fsConstants.X_OK);
    } catch (err) {
      throw new NativeWorkerError('executable_not_executable', `native worker ${resolved} is not executable by this user`, { cause: err });
    }
  }
  return resolved;
}

function handshakeError(err) {
  const code = err.code === 'incompatible_protocol' ? 'incompatible_worker' : 'invalid_handshake';
  const source = err instanceof WorkerErrorResponse ? 'the worker rejected the handshake' : 'invalid handshake reply';
  return new NativeWorkerError(code, `${source}: ${err.message}`, { cause: err });
}

class NativeWorkerConnection {
  #executable;
  #options;
  #child = null;
  #handlers = null;
  #decoder = new FrameDecoder();
  #state = 'starting';
  #identity = null;
  #failure = null;
  #startup = null;
  #startupTimer = null;
  #pending = null;
  #nextId = 1;
  #jobs = false;
  #recovery = false;
  #stderrTail = Buffer.alloc(0);
  #stderrBytes = 0;
  #exit = null;
  #exited;
  #resolveExited;
  #streamsClosed;
  #resolveStreamsClosed;
  #stdoutEnded = false;
  #streamError = null;
  #drainTimer = null;
  #termination = null;
  #awaitingLateExit = false;
  #closing = null;

  constructor(executable, options) {
    this.#executable = executable;
    this.#options = options;
    this.#exited = new Promise((resolve) => { this.#resolveExited = resolve; });
    this.#streamsClosed = new Promise((resolve) => { this.#resolveStreamsClosed = resolve; });
  }

  get executable() { return this.#executable; }
  get pid() { return this.#child?.pid; }
  get state() { return this.#state; }
  get identity() { return this.#identity; }
  // True once the worker granted the job capability.
  get jobs() { return this.#jobs; }
  // True once the worker granted the recovery capability.
  get recovery() { return this.#recovery; }
  // True for the production composition, which holds every job at its
  // execution gate until `job_proceed`.
  get gated() { return Boolean(this.#options.production); }
  get failure() { return this.#failure; }
  // Set only from the child's 'exit' event (or a spawn that created no process).
  get exit() { return this.#exit; }
  get exited() { return this.#exited; }

  diagnostics() {
    return {
      stderr: this.#stderrTail.toString('utf8'),
      stderrBytes: this.#stderrBytes,
      stderrTruncated: this.#stderrBytes > this.#stderrTail.length,
    };
  }

  async start() {
    const ready = new Promise((resolve, reject) => { this.#startup = { resolve, reject }; });
    const { leadingArgs, qualifyJobs, production } = this.#options;
    const jobArgs = qualifyJobs ? [JOBS_FLAG, qualifyJobs.inputRoot, qualifyJobs.workspaceRoot] : [];
    const { codec, database, recovery } = qualifyJobs || {};
    if (codec) jobArgs.push(CODEC_FLAG, codec.node, codec.adapter);
    if (database) jobArgs.push(DATABASE_FLAG, database.path, database.generation);
    if (recovery) jobArgs.push(RECOVERY_FLAG, recovery.projectsRoot, recovery.nativeRoot, recovery.rootLabel);
    if (production) {
      jobArgs.push(
        PRODUCTION_FLAG, production.database.path, production.database.generation, production.projectsRoot,
        production.codec.node, production.codec.adapter,
      );
    }
    const args = [...leadingArgs, PROTOCOL_FLAG, ...jobArgs];
    try {
      this.#child = spawn(this.#executable, args, {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
      });
    } catch (err) {
      throw new NativeWorkerError('spawn_failed', `could not start ${this.#executable}: ${err.message}`, { cause: err });
    }
    this.#options.hooks?.spawned?.(this.#child);
    this.#attach();
    const { startupTimeoutMs } = this.#options;
    this.#startupTimer = setTimeout(() => this.#fail(new NativeWorkerError(
      'startup_timeout',
      `worker did not complete the handshake within ${startupTimeoutMs} ms`,
    )), startupTimeoutMs);
    this.#child.stdin.write(encodeFrame(helloMessage(undefined, this.#requestedCapabilities())));
    let error = null;
    try {
      await ready;
    } catch (err) {
      error = err;
    }
    // `ready` resolves on the handshake, but output delivered with it (such
    // as an unsolicited message in the same chunk) can fail the connection
    // before this continuation runs. A failed connection is never returned.
    error ??= this.#failure;
    if (!error) return;
    try {
      error.exit = await this.#terminate();
    } catch (terminationError) {
      terminationError.cause = error;
      terminationError.diagnostics = this.diagnostics();
      throw terminationError;
    } finally {
      this.#state = 'closed';
    }
    error.diagnostics = this.diagnostics();
    throw error;
  }

  #requestedCapabilities() {
    const { qualifyJobs, production } = this.#options;
    if (production) return [JOB_CAPABILITY, RECOVERY_CAPABILITY];
    if (!qualifyJobs) return undefined;
    return qualifyJobs.recovery ? [JOB_CAPABILITY, RECOVERY_CAPABILITY] : [JOB_CAPABILITY];
  }

  // Sends one qualification ping and resolves with the echoed payload. A
  // worker error frame in reply ends the connection.
  ping(payload, { timeoutMs: requestTimeoutMs = this.#options.requestTimeoutMs } = {}) {
    return this.#request({
      label: (id) => `qualification ping ${id}`,
      build: (id) => pingMessage(id, payload),
      read: readPingReply,
      requestTimeoutMs,
      fatalWorkerErrors: true,
      settle: (id, echoed, roundTripMs) => ({ id, payload: echoed, roundTripMs }),
    });
  }

  // Relays one job request (`job_submit`, `job_query`, `job_cancel`,
  // `job_release`, `job_proceed`, `job_registration`, `job_report`, `engine_query`,
  // `engine_drain` or `engine_shutdown`) and resolves with the
  // worker's reply fields. A worker rejection of the request, such as
  // `capacity_reached` or `unknown_job`, rejects with WorkerErrorResponse and
  // leaves the connection usable; a malformed or uncorrelated reply ends it.
  // Requires the granted job capability.
  // The records-only `recovery_view`, `recovery_obligations` and
  // `recovery_result` requests take the same path and require the granted
  // recovery capability.
  jobRequest(type, fields = {}, { timeoutMs: requestTimeoutMs = this.#options.requestTimeoutMs } = {}) {
    if (this.#state === 'ready' && !this.#jobs) {
      return Promise.reject(new NativeWorkerError('capability_unavailable', 'the worker did not grant the job capability'));
    }
    if (this.#state === 'ready' && RECOVERY_REQUESTS.includes(type) && !this.#recovery) {
      return Promise.reject(new NativeWorkerError('capability_unavailable', 'the worker did not grant the recovery capability'));
    }
    // The reply is checked against the request as encoded, not against `fields`.
    let request;
    return this.#request({
      label: (id) => `job request ${id} (${type})`,
      build: (id) => {
        request = jobRequestMessage(id, type, fields);
        return request;
      },
      read: (message) => readJobReply(message, request),
      requestTimeoutMs,
      fatalWorkerErrors: false,
      settle: (id, reply) => reply,
    });
  }

  // Only one request may be outstanding; there is no request queue.
  #request({ label, build, read, requestTimeoutMs, fatalWorkerErrors, settle }) {
    if (this.#state !== 'ready') return Promise.reject(this.#unavailableError());
    if (this.#pending) {
      return Promise.reject(new NativeWorkerError('request_in_progress', 'a request is already outstanding'));
    }
    const id = this.#nextId;
    let frame;
    try {
      timeoutMs('timeoutMs', requestTimeoutMs);
      frame = encodeFrame(build(id));
    } catch (err) {
      return Promise.reject(new NativeWorkerError('invalid_request', err.message, { cause: err }));
    }
    this.#nextId += 1;
    return new Promise((resolve, reject) => {
      const started = performance.now();
      // A late reply would leave the stream position unknown, so a timeout ends the connection.
      const timer = setTimeout(() => this.#fail(new NativeWorkerError(
        'request_timeout',
        `no reply to ${label(id)} within ${requestTimeoutMs} ms`,
      )), requestTimeoutMs);
      this.#pending = {
        id,
        label: label(id),
        read,
        fatalWorkerErrors,
        timer,
        resolve: (value) => resolve(settle(id, value, performance.now() - started)),
        reject,
      };
      this.#child.stdin.write(frame);
    });
  }

  // Closes the worker's input so it exits at end of input, then escalates.
  // Resolves only once the process has actually exited; safe to call repeatedly.
  // If exit was not confirmed by the SIGKILL deadline, calls reject with
  // termination_unconfirmed until the process is seen to exit; later calls
  // then resolve with that exit, marked `lateExit`.
  close() {
    this.#closing ??= (async () => {
      if (this.#state === 'ready') this.#state = 'closing';
      this.#settlePending((p) => p.reject(new NativeWorkerError('closed', 'the native worker connection was closed')));
      try {
        return await this.#terminate();
      } finally {
        this.#state = 'closed';
      }
    })();
    return this.#closing;
  }

  #unavailableError() {
    if (this.#failure) {
      return new NativeWorkerError('not_connected', `the native worker connection failed: ${this.#failure.message}`, { cause: this.#failure });
    }
    return new NativeWorkerError('closed', 'the native worker connection is closed');
  }

  #isActive() {
    return this.#state === 'starting' || this.#state === 'ready';
  }

  #attach() {
    const child = this.#child;
    const h = {
      error: (err) => this.#onProcessError(err),
      exit: (code, signal) => this.#onExit(code, signal),
      close: () => this.#resolveStreamsClosed(),
      stdoutData: (chunk) => this.#onData(chunk),
      stdoutEnd: () => this.#onStdoutEnd(),
      streamError: (err) => this.#onStreamError(err),
      stderrData: (chunk) => this.#recordStderr(chunk),
      // stderr is diagnostics only; its failure must not affect the connection.
      stderrError: () => {},
    };
    this.#handlers = h;
    child.on('error', h.error);
    child.on('exit', h.exit);
    child.on('close', h.close);
    child.stdout.on('data', h.stdoutData);
    child.stdout.on('end', h.stdoutEnd);
    child.stdout.on('error', h.streamError);
    child.stdin.on('error', h.streamError);
    child.stderr.on('data', h.stderrData);
    child.stderr.on('error', h.stderrError);
  }

  #detach() {
    const child = this.#child;
    const h = this.#handlers;
    if (!child || !h) return;
    this.#handlers = null;
    child.off('error', h.error);
    child.off('exit', h.exit);
    child.off('close', h.close);
    child.stdout.off('data', h.stdoutData);
    child.stdout.off('end', h.stdoutEnd);
    child.stdout.off('error', h.streamError);
    child.stdin.off('error', h.streamError);
    child.stderr.off('data', h.stderrData);
    child.stderr.off('error', h.stderrError);
    // Destroying without an error emits no further 'error' events.
    child.stdin.destroy();
    child.stdout.destroy();
    child.stderr.destroy();
  }

  #recordStderr(chunk) {
    const limit = this.#options.stderrLimitBytes;
    this.#stderrBytes += chunk.length;
    const combined = chunk.length >= limit ? chunk.subarray(chunk.length - limit) : Buffer.concat([this.#stderrTail, chunk]);
    // Copy so the tail never retains a large chunk's backing buffer.
    this.#stderrTail = Buffer.from(combined.subarray(Math.max(0, combined.length - limit)));
  }

  #onProcessError(err) {
    if (this.#child.pid === undefined) {
      // The spawn created no process, so there is nothing left to terminate.
      this.#recordExit(null, null);
      this.#resolveStreamsClosed();
      this.#fail(new NativeWorkerError('spawn_failed', `could not start ${this.#executable}: ${err.message}`, { cause: err }));
      return;
    }
    this.#fail(new NativeWorkerError('process_error', `worker process error: ${err.message}`, { cause: err }));
  }

  #recordExit(code, signal) {
    if (this.#exit) return;
    this.#exit = Object.freeze({ pid: this.#child?.pid, code, signal });
    // Publish the late-exit result before `exited` notifies anyone, so a
    // close() made on seeing the exit never returns the stale rejection.
    if (this.#awaitingLateExit) this.#settleLateExit();
    this.#resolveExited(this.#exit);
  }

  #onExit(code, signal) {
    this.#recordExit(code, signal);
    this.#connectionLost();
  }

  #onStdoutEnd() {
    this.#stdoutEnded = true;
    if (this.#isActive()) {
      try {
        this.#decoder.end();
      } catch (err) {
        this.#fail(new NativeWorkerError('protocol_error', `worker output ended inside a frame: ${err.message}`, { cause: err }));
        return;
      }
    }
    this.#connectionLost();
  }

  #onStreamError(err) {
    this.#streamError ??= err;
    this.#connectionLost();
  }

  // Exit, end of output and a broken pipe arrive in no fixed order; classify
  // once both exit and end of output are known, or after a short drain.
  #connectionLost() {
    if (!this.#isActive()) return;
    if (this.#exit && this.#stdoutEnded) {
      this.#classifyLoss();
      return;
    }
    this.#drainTimer ??= setTimeout(() => this.#classifyLoss(), DRAIN_MS);
  }

  #classifyLoss() {
    if (!this.#isActive()) return;
    const starting = this.#state === 'starting';
    if (this.#exit) {
      this.#fail(new NativeWorkerError(
        starting ? 'exited_before_handshake' : 'worker_exited',
        `worker exited with ${describeExit(this.#exit)} ${starting ? 'before completing the handshake' : 'unexpectedly'}`,
      ));
    } else if (this.#streamError) {
      this.#fail(new NativeWorkerError('stream_error', `worker communication failed: ${this.#streamError.message}`, { cause: this.#streamError }));
    } else {
      this.#fail(new NativeWorkerError('stream_closed', 'worker closed its output while still running'));
    }
  }

  #onData(chunk) {
    if (!this.#isActive()) return;
    let messages;
    try {
      messages = this.#decoder.push(chunk);
    } catch (err) {
      this.#fail(this.#state === 'starting'
        ? handshakeError(err)
        : new NativeWorkerError('protocol_error', `invalid worker output: ${err.message}`, { cause: err }));
      return;
    }
    for (const message of messages) {
      if (!this.#isActive()) return;
      this.#onMessage(message);
    }
  }

  #onMessage(message) {
    if (this.#state === 'starting') {
      try {
        this.#identity = readHelloReply(message, { capabilities: this.#requestedCapabilities() });
      } catch (err) {
        this.#fail(handshakeError(err));
        return;
      }
      const { qualifyJobs, production } = this.#options;
      if (qualifyJobs || production) {
        if (!this.#identity.capabilities.includes(JOB_CAPABILITY)) {
          this.#fail(new NativeWorkerError('capability_unavailable', 'the worker did not grant the job capability'));
          return;
        }
        this.#jobs = true;
        if (production || qualifyJobs.recovery) {
          if (!this.#identity.capabilities.includes(RECOVERY_CAPABILITY)) {
            this.#fail(new NativeWorkerError('capability_unavailable', 'the worker did not grant the recovery capability'));
            return;
          }
          this.#recovery = true;
        }
      }
      clearTimeout(this.#startupTimer);
      this.#startupTimer = null;
      this.#state = 'ready';
      this.#startup.resolve();
      return;
    }
    const pending = this.#pending;
    if (!pending) {
      this.#fail(new NativeWorkerError('unexpected_message', `worker sent "${message.type}" with no request outstanding`));
      return;
    }
    let value;
    try {
      value = pending.read(message, pending.id);
    } catch (err) {
      const rejected = err instanceof WorkerErrorResponse;
      if (rejected && !pending.fatalWorkerErrors) {
        this.#settlePending((p) => p.reject(err));
        return;
      }
      const code = rejected ? 'worker_error' : 'protocol_error';
      this.#fail(new NativeWorkerError(code, `${pending.label} failed: ${err.message}`, { cause: err }));
      return;
    }
    this.#settlePending((p) => p.resolve(value));
  }

  #settlePending(settle) {
    const pending = this.#pending;
    if (!pending) return;
    this.#pending = null;
    clearTimeout(pending.timer);
    settle(pending);
  }

  // Ends the connection after the first failure; later failures are consequences.
  #fail(error) {
    if (!this.#isActive()) return;
    const starting = this.#state === 'starting';
    this.#failure = error;
    this.#state = 'failed';
    clearTimeout(this.#startupTimer);
    this.#startupTimer = null;
    this.#settlePending((p) => p.reject(error));
    if (starting) {
      this.#startup.reject(error);
    } else {
      // Nobody awaits termination here; close() or `exited` observe it.
      this.#terminate().catch(() => {});
    }
  }

  #terminate() {
    this.#termination ??= this.#runTermination();
    return this.#termination;
  }

  // A signal request is not proof of exit: each step waits for the child's
  // 'exit' event, and the result reports which step the process exited after.
  async #runTermination() {
    const { gracefulExitTimeoutMs, terminateTimeoutMs, killTimeoutMs } = this.#options;
    let escalation = 'none';
    if (!this.#exit) {
      this.#child.stdin.end();
      if (!(await settlesWithin(this.#exited, gracefulExitTimeoutMs))) {
        escalation = null;
        for (const [signal, ms] of [['SIGTERM', terminateTimeoutMs], ['SIGKILL', killTimeoutMs]]) {
          this.#child.kill(signal);
          if (await settlesWithin(this.#exited, ms)) {
            escalation = signal;
            break;
          }
        }
      }
    }
    if (!this.#exit) {
      const error = new NativeWorkerError(
        'termination_unconfirmed',
        `worker process ${this.pid} did not exit after SIGKILL within ${killTimeoutMs} ms`,
      );
      error.diagnostics = this.diagnostics();
      this.#awaitingLateExit = true;
      throw error;
    }
    return this.#finishTermination({ escalation });
  }

  // The listeners stay attached until the process exits, because the 'exit'
  // event is the only proof of termination. When it arrives this releases
  // them and replaces the cached failure, so a later close() reports the exit
  // instead of the stale rejection. The rejection already delivered stands:
  // exit was not confirmed in time.
  #settleLateExit() {
    this.#awaitingLateExit = false;
    this.#termination = this.#finishTermination({ escalation: 'SIGKILL', lateExit: true });
    this.#closing = null;
  }

  async #finishTermination(details) {
    // Let the pipes deliver any remaining stderr before releasing them.
    await settlesWithin(this.#streamsClosed, DRAIN_MS);
    this.#release();
    return Object.freeze({ ...this.#exit, ...details });
  }

  #release() {
    clearTimeout(this.#startupTimer);
    clearTimeout(this.#drainTimer);
    this.#startupTimer = null;
    this.#drainTimer = null;
    this.#detach();
  }
}

// Starts the worker and resolves once its handshake has been validated. On any
// startup failure the process is terminated before the returned promise
// rejects; the error carries `exit` and `diagnostics` where available.
//
// `qualifyJobs: { inputRoot, workspaceRoot }` starts the worker's explicit
// job-qualification composition, which may read inputs only beneath
// `inputRoot` and allocates its private workspaces only beneath
// `workspaceRoot`: two existing disposable directories, neither inside the
// other. Jobs name inputs relative to `inputRoot`; the worker opens, stages
// and cleans up, and this module never touches those paths. `codec: true`
// adds the worker's codec and its `archive` and `watermark` workloads, run as
// this process's own Node.js executable with src/native/codec-adapter.js;
// `codec: { node, adapter }` names other absolute paths (tests). Jobs never
// choose them. `database: { path, generation }` gives that session the native
// effect store for the database at the absolute `path`, as of the
// `creation_operation_generation` the caller read from it: the worker refuses
// to start against any other generation, and closes the store only after its
// jobs have settled. A database may therefore be replaced only after `close()`
// has resolved, because only the confirmed exit proves that no native
// connection to it remains; a later session needs the new generation.
// `recovery: { projectsRoot, nativeRoot, rootLabel }`, which requires
// `database` and excludes `codec`, adds the recovery qualification composition:
// native recovery of the projects beneath the absolute `projectsRoot`, whose
// directories it records under `rootLabel`, with its private data in the
// separate absolute `nativeRoot` on the same storage. Startup fails with
// `capability_unavailable` unless the job capability, and with `recovery` the
// recovery capability, is granted. `leadingArgs` (arguments before the protocol flag) exists so tests
// can run a script fixture through the Node executable; the bundled worker
// takes none. `hooks.spawned(child)` is a test-only observer.
//
// `production: { database: { path, generation }, projectsRoot, codec? }`,
// instead of `qualifyJobs`, starts the worker's dormant production composition:
// the approved production limits, every job held at its execution gate until
// `job_proceed`, native recovery of the projects beneath the absolute
// `projectsRoot` under the root label `projects` with its private data in the
// reserved workspace `<projectsRoot>/.creatorcrate-native`, and the codec
// (`codec` as for `qualifyJobs`, by default this process's Node.js with
// src/native/codec-adapter.js). Startup fails with
// `capability_unavailable` unless both the job and the recovery capability are
// granted. The database contract is that of `qualifyJobs.database`. The worker
// binds a database holding no workspace ownership token to a workspace it
// creates, and otherwise uses the workspace only while its ownership marker
// holds the database's token; an unbound, mismatched or missing workspace
// fails startup without anything being adopted, created or changed.
export async function startNativeWorker(options = {}) {
  const settings = {
    ...NATIVE_WORKER_DEFAULTS, leadingArgs: [], hooks: undefined, qualifyJobs: false, production: false, ...options,
  };
  const { qualifyJobs, production } = settings;
  if (production !== false) {
    const codec = production?.codec === undefined || production?.codec === true
      ? { node: process.execPath, adapter: CODEC_ADAPTER } : production.codec;
    if (qualifyJobs !== false || production === null || typeof production !== 'object'
      || production.database === null || typeof production.database !== 'object'
      || typeof production.database.path !== 'string' || !path.isAbsolute(production.database.path)
      || !GENERATION_PATTERN.test(production.database.generation)
      || typeof production.projectsRoot !== 'string' || !path.isAbsolute(production.projectsRoot)
      || codec === null || typeof codec !== 'object'
      || ![codec.node, codec.adapter].every((file) => typeof file === 'string' && path.isAbsolute(file))) {
      throw new TypeError('production must be { database: { path, generation }, projectsRoot, codec? } with absolute paths, without qualifyJobs');
    }
    settings.production = {
      database: { path: production.database.path, generation: production.database.generation },
      projectsRoot: production.projectsRoot,
      codec: { node: codec.node, adapter: codec.adapter },
    };
  }
  if (qualifyJobs !== false && !(qualifyJobs !== null && typeof qualifyJobs === 'object'
    && [qualifyJobs.inputRoot, qualifyJobs.workspaceRoot].every((root) => typeof root === 'string' && root !== ''))) {
    throw new TypeError('qualifyJobs must be false or { inputRoot, workspaceRoot } with non-empty paths');
  }
  if (qualifyJobs && qualifyJobs.codec !== undefined && qualifyJobs.codec !== false) {
    const codec = qualifyJobs.codec === true ? { node: process.execPath, adapter: CODEC_ADAPTER } : qualifyJobs.codec;
    if (codec === null || typeof codec !== 'object'
      || ![codec.node, codec.adapter].every((file) => typeof file === 'string' && path.isAbsolute(file))) {
      throw new TypeError('qualifyJobs.codec must be true, false or { node, adapter } with absolute paths');
    }
    settings.qualifyJobs = { ...settings.qualifyJobs, codec: { node: codec.node, adapter: codec.adapter } };
  }
  if (qualifyJobs && qualifyJobs.database !== undefined) {
    const { database } = qualifyJobs;
    if (database === null || typeof database !== 'object' || typeof database.path !== 'string'
      || !path.isAbsolute(database.path) || !GENERATION_PATTERN.test(database.generation)) {
      throw new TypeError('qualifyJobs.database must be { path, generation } with an absolute path and a database generation');
    }
    settings.qualifyJobs = { ...settings.qualifyJobs, database: { path: database.path, generation: database.generation } };
  }
  if (qualifyJobs && qualifyJobs.recovery !== undefined) {
    const { recovery } = qualifyJobs;
    if (recovery === null || typeof recovery !== 'object'
      || ![recovery.projectsRoot, recovery.nativeRoot].every((root) => typeof root === 'string' && path.isAbsolute(root))
      || !ROOT_LABEL_PATTERN.test(recovery.rootLabel) || !settings.qualifyJobs.database || settings.qualifyJobs.codec) {
      throw new TypeError('qualifyJobs.recovery must be { projectsRoot, nativeRoot, rootLabel } with absolute roots and a root label, with a database and without a codec');
    }
    settings.qualifyJobs = {
      ...settings.qualifyJobs,
      recovery: { projectsRoot: recovery.projectsRoot, nativeRoot: recovery.nativeRoot, rootLabel: recovery.rootLabel },
    };
  }
  for (const name of ['startupTimeoutMs', 'requestTimeoutMs', 'gracefulExitTimeoutMs', 'terminateTimeoutMs', 'killTimeoutMs']) {
    timeoutMs(name, settings[name]);
  }
  if (!Number.isSafeInteger(settings.stderrLimitBytes) || settings.stderrLimitBytes <= 0) {
    throw new TypeError('stderrLimitBytes must be a positive integer');
  }
  if (!Array.isArray(settings.leadingArgs) || settings.leadingArgs.some((arg) => typeof arg !== 'string')) {
    throw new TypeError('leadingArgs must be an array of strings');
  }
  const executable = await resolveExecutable(options.executable);
  const connection = new NativeWorkerConnection(executable, settings);
  await connection.start();
  return connection;
}
