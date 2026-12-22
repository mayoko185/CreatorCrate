// Connection and process-lifetime supervision for the bundled Rust worker
// (native/). It only starts the worker in its private protocol mode, validates
// the handshake, carries the qualification ping and, in the job-qualification
// and production compositions, job requests, detects failure, keeps a bounded
// stderr tail and shuts the process down with verified exit. Native job
// admission, scheduling, lifecycle, gates, cancellation and outcomes belong to
// the worker: this module carries requests and keeps no job state. Nothing in
// production starts it; see src/native/qualify-worker.js,
// src/native/processing-client.js and src/native/recovery.js.
//
// Transport (D3-DEC11 to DEC13, D3-DEC21). A job composition negotiates the
// `correlated` capability: one physical reader and one physical writer, and
// up to 8 ordinary, 8 protected bulk, 8 protected control and 1 retirement
// exchange outstanding at once, each answered by its id, out of order. A
// request is protected only when it presents the owner token of what it
// names (the delivery channel holds the tokens); `engine_shutdown` takes the
// retirement exchange. Requests beyond an exchange class's credit wait here
// in that class's queue; new work (submissions and new reads) is encoded as
// it is queued and bounded (264 frames and the N8 caller allowance), so only
// new work is ever answered as busy here. One frame is written at a time and
// the next only once the stream has taken it; a written frame is not an
// answer, so its exchange stays owned until its reply has been received and
// decoded. Requests naming the same job, read or submission sequence reach
// the worker in the order they were made. Replies are decoded one frame at a
// time, each charged at 24 bytes a payload byte against the ordinary (N1) or
// protected (N2) decoding allowance from before it is parsed until its
// caller's `consume` has finished with it; a frame that does not fit waits
// undecoded in its exchange, holding only that exchange. A result page is
// never decoded here: its counted frame goes to its consumer as it is.
//
// There are deliberately no retries, restarts or heartbeats: any connection
// failure ends the connection and terminates the process, and every request
// still here is settled once with what is known of it (never sent, or
// possibly received by the worker). A session of a database fences it until
// its exit is confirmed. A worker that does not grant `correlated` is served
// one exchange at a time, as the original contract requires.
//
// A job composition started with `authentication: true` also asks for typed
// authentication requests. Their request bodies and frames are cleared once
// written and their reply frames once decoded; their decoded strings and the
// stream's own chunks are the runtime's and are not cleared.
//
// In the Rust-led deployment (NAA-R11-02-DEP-01 Option T2) the native process
// is the parent: it owns the installation, establishes authentication and
// launches this process as its covered frontend, with the protocol channel
// inherited as a descriptor (`connectNativeHost`). The connection is the same,
// over that channel instead of a child's pipes; the host owns its own
// process lifetime and this process's, so nothing here signals it.

import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { constants as fsConstants } from 'node:fs';
import { access, stat } from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { fileURLToPath } from 'node:url';
import {
  AUTHENTICATION_CAPABILITY, AUTHENTICATION_CONTROL, AUTHENTICATION_REQUESTS, BULK_REQUESTS, CONTROL_REQUESTS,
  CORRELATED_CAPABILITY, EXCHANGES, FrameReader, ISSUANCE_REQUESTS, JOB_CAPABILITY, READ_REQUESTS, RECOVERY_CAPABILITY, RECOVERY_REQUESTS,
  WorkerErrorResponse, WorkerProtocolError, decodeMessage, encodeFrame,
  encodeRequestBody, helloMessage, isCanonicalDecimal, pingMessage, readHelloReply, readJobReply, readPingReply,
  requestExpectation, requestFrame, routedId, scanEnvelope,
} from './worker-protocol.js';

const MIB = 1024 * 1024;
const FRAME_BYTES = 4 + 64 * 1024;

/**
 * The approved Node communication allowance of one connected session
 * (D3-DEC21, provisional; RS-01 qualifies it). Explicit frame backing:
 * ordinary 280 frames (264 waiting new-work frames, 8 outbound, 8 inbound),
 * protected 290 (256 delivered result pages, 8 + 8 outbound and 8 + 8
 * inbound bulk and control, 1 + 1 retirement), shared 2 (the partial input
 * frame and the one frame being written). Additional: N1 decoded ordinary
 * and N2 decoded protected responses (24 bytes a payload byte, 8 and 17
 * maximal frames), N3 256 result consumers, N4 to N7 descriptors,
 * subscribers, shared statuses and subscriber projections, N8 the caller
 * objects of waiting new work, N9 transient decoding and stream reading, and
 * runtime headroom. Separate ordinary, protected and shared ownership: no
 * figure lends to another. Accounting ceilings, nothing preallocated.
 *
 * `authentication` is the dedicated allowance of a session granted the
 * `authentication` capability (NAA-WP5-B-ALLOC-01), beyond the HTTP body
 * parsing that produced its inputs: at most 16 admitted requests (10 of
 * them credential requests), each charged up to 204,760 bytes of mutable
 * representation, and at most 8 input pages in flight, each a page string of
 * 49,152 characters and its frame of 65,540 bytes. The figures bound no
 * input: a request never holds a representation of its whole input, only
 * the UTF-16LE workspace of the one page it is encoding (at most 36,864
 * bytes, taken under a page permit and cleared before the page is sent), so
 * at most 8 workspaces exist at once. Requests, replies and their decoding
 * are otherwise charged to the figures above.
 */
export const NODE_COMMUNICATION = Object.freeze({
  frameBytes: FRAME_BYTES,
  frames: Object.freeze({ ordinary: 280, protected: 290, shared: 2 }),
  frameBacking: Object.freeze({ ordinary: 18_351_200, protected: 19_006_600, shared: 131_080, total: 37_488_880 }),
  decodedCharge: 24,
  ordinaryDecoded: 12_582_912,
  protectedDecoded: 26_738_688,
  resultConsumers: 17_825_792,
  consumers: 256,
  consumerBytes: 64 * 1024 + 4096,
  descriptors: 874,
  descriptorBytes: 1024,
  subscribers: 4096,
  subscriberBytes: 256,
  sharedStatuses: 64,
  sharedStatusBytes: 24 * 1024,
  projections: 4096,
  projectionBytes: 4096,
  newWorkWaiting: 264,
  newWorkCallers: 24 * MIB,
  transient: 192 * 1024,
  headroom: 31_414_272,
  additional: 128 * MIB,
  authentication: Object.freeze({
    requests: 16,
    credentialRequests: 10,
    representationBytes: 204_760,
    pages: 8,
    pageCharacters: 49_152,
    pageFrameBytes: 65_540,
    total: 4_193_696,
  }),
  total: 175_900_304,
});
{
  const c = NODE_COMMUNICATION;
  const n47 = c.descriptors * c.descriptorBytes + c.subscribers * c.subscriberBytes
    + c.sharedStatuses * c.sharedStatusBytes + c.projections * c.projectionBytes;
  const checks = [
    c.frames.ordinary * FRAME_BYTES === c.frameBacking.ordinary,
    c.frames.protected * FRAME_BYTES === c.frameBacking.protected,
    c.frames.shared * FRAME_BYTES === c.frameBacking.shared,
    c.frameBacking.ordinary + c.frameBacking.protected + c.frameBacking.shared === c.frameBacking.total,
    c.ordinaryDecoded === 8 * c.decodedCharge * 64 * 1024,
    c.protectedDecoded === 17 * c.decodedCharge * 64 * 1024,
    c.resultConsumers === c.consumers * c.consumerBytes,
    n47 === 20_293_632,
    c.ordinaryDecoded + c.protectedDecoded + c.resultConsumers + n47 + c.newWorkCallers + c.transient
      + c.headroom === c.additional,
    c.authentication.requests * c.authentication.representationBytes
      + c.authentication.pages * (c.authentication.pageCharacters + c.authentication.pageFrameBytes)
      === c.authentication.total,
    c.authentication.pageFrameBytes === FRAME_BYTES,
    c.additional + c.frameBacking.total + c.authentication.total === c.total,
  ];
  if (checks.includes(false)) throw new Error('the Node communication allowance does not add up');
}

// Requests that start new work; every other request serves work already
// under way or asks for status.
const NEW_WORK = new Set(['job_submit', ...ISSUANCE_REQUESTS, 'auth_begin', ...READ_REQUESTS.keys()]);
// Requests whose frames and replies carry credentials, session tokens or
// CSRF tokens: their request bodies, frames and reply payloads are cleared
// once the stream or the decoder is done with them.
const SENSITIVE = new Set(AUTHENTICATION_REQUESTS);
// The requests whose page replies may be consumed raw, and the reply type
// each page arrives as: never decoded here, held until its consumer is done.
const RAW_PAGES = new Map([['result_read', 'result_page'], ['report_read', 'report_page']]);
// Requests a correlated session keeps in order with the job or read they name.
const JOB_KEYED = new Set(['job_proceed', 'job_cancel', 'job_abandon', 'job_registration', 'job_report', 'job_release',
  'result_read', 'result_release', 'result_publish_report', 'report_read', 'report_release']);
const READ_KEYED = new Set(['read_query', 'read_release']);
const AUTH_KEYED = new Set(['auth_input', 'auth_query', 'auth_release', 'auth_resolve']);
// A waiting lower class is served after this many consecutive higher ones,
// as the worker's own writer does (transport::FAIRNESS).
const FAIRNESS = 4;
const CLASS_ORDER = ['control', 'bulk', 'ordinary'];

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

// Marks a request refused before anything of it was written: the worker
// never saw it, so nothing it named was admitted or changed.
function unsent(error) {
  error.sent = false;
  return error;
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

// The environment variable through which the native host names the
// inherited channel descriptor of its frontend.
export const NATIVE_CHANNEL_VARIABLE = 'CREATORCRATE_NATIVE_CHANNEL_FD';

// Set by the native host at launch (`connected::GENERATION_VARIABLE`): the
// creation generation of the database its initializer established and its own
// store verified.
export const NATIVE_GENERATION_VARIABLE = 'CREATORCRATE_NATIVE_GENERATION';

// The host's channel presented as the connection's child: one duplex socket
// for input and output, no stderr (the host writes its own diagnostics), and
// "exit" when the channel has closed, the host having ended the session. It
// is never signalled.
function hostChannel(fd) {
  const socket = new net.Socket({ fd, readable: true, writable: true, allowHalfOpen: false });
  const channel = new EventEmitter();
  channel.pid = process.ppid;
  channel.stdin = socket;
  channel.stdout = socket;
  channel.stderr = new PassThrough();
  channel.stderr.end();
  channel.kill = () => false;
  socket.once('close', () => {
    channel.emit('exit', null, null);
    channel.emit('close');
  });
  return channel;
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
  #reader = new FrameReader();
  #state = 'starting';
  #identity = null;
  #failure = null;
  #startup = null;
  #startupTimer = null;
  #nextId = 1;
  #jobs = false;
  #recovery = false;
  #correlated = false;
  #authentication = false;
  // Exchanges held per class: from the write of a request until its reply
  // was received and decoded (or handed over raw).
  #held = { ordinary: 0, bulk: 0, control: 0, retirement: 0 };
  // Requests waiting for their class's credit or the writer, in call order;
  // ordinary requests in two lanes that take turns.
  #queues = { retirement: [], control: [], bulk: [], new: [], query: [] };
  #passed = { control: 0, bulk: 0, ordinary: 0 };
  #laneTurn = 'query';
  // Unwritten requests per ordering key, oldest first.
  #keyed = new Map();
  // Written requests awaiting their reply, by exchange id.
  #outstanding = new Map();
  // The one request being written.
  #writing = null;
  #fenced = false;
  #newWaiting = 0;
  #callerCharged = 0;
  #decodedCharged = { ordinary: 0, protected: 0 };
  // Received replies waiting undecoded for their decoding allowance.
  #parked = { ordinary: [], protected: [] };
  #pagesHeld = 0;
  #peaks = {
    ordinary: 0, bulk: 0, control: 0, retirement: 0, newWaiting: 0, callerCharged: 0,
    decodedOrdinary: 0, decodedProtected: 0, parkedOrdinary: 0, parkedProtected: 0, pagesHeld: 0,
  };
  #framesWritten = 0;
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
  #closeDeadline = null;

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
  // True once the worker granted correlated exchanges.
  get correlated() { return this.#correlated; }
  // True once the worker granted typed authentication requests
  // (src/native/authentication-client.js). A grant is not an owner: a worker
  // whose engine has none answers every request `authentication_unavailable`.
  get authentication() { return this.#authentication; }
  // The worker session's identity, a canonical decimal, in a correlated job session.
  get session() { return this.#identity?.session ?? null; }

  /**
   * What the transport owns now and the most it owned at once: exchanges
   * per class, waiting new work and its caller allowance, decoding charges
   * and undecoded replies per allowance, result pages held by consumers, and
   * frames written. Observation only.
   */
  communication() {
    return Object.freeze({
      correlated: this.#correlated,
      held: Object.freeze({ ...this.#held }),
      waiting: Object.freeze(Object.fromEntries(Object.entries(this.#queues).map(([lane, queue]) => [lane, queue.length]))),
      outstanding: this.#outstanding.size,
      newWaiting: this.#newWaiting,
      callerCharged: this.#callerCharged,
      decoded: Object.freeze({ ...this.#decodedCharged }),
      parked: Object.freeze({ ordinary: this.#parked.ordinary.length, protected: this.#parked.protected.length }),
      pagesHeld: this.#pagesHeld,
      writing: this.#writing !== null,
      framesWritten: this.#framesWritten,
      fenced: this.#fenced,
      peaks: Object.freeze({ ...this.#peaks }),
    });
  }
  // True for the production composition (and the host's, which is one),
  // which holds every job at its execution gate until `job_proceed`.
  get gated() { return Boolean(this.#options.production || this.#options.host); }
  // True when this process is the native host's frontend.
  get hosted() { return Boolean(this.#options.host); }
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
      this.#child = this.#options.host
        ? hostChannel(this.#options.host.fd)
        : spawn(this.#executable, args, { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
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

  // A job composition asks for correlated exchanges; the qualification
  // handshake without jobs keeps the original reply.
  #requestedCapabilities() {
    const { qualifyJobs, production, authentication, host } = this.#options;
    let requested;
    if (production || host) requested = [JOB_CAPABILITY, RECOVERY_CAPABILITY, CORRELATED_CAPABILITY];
    else if (!qualifyJobs) return undefined;
    else {
      requested = qualifyJobs.recovery
        ? [JOB_CAPABILITY, RECOVERY_CAPABILITY, CORRELATED_CAPABILITY] : [JOB_CAPABILITY, CORRELATED_CAPABILITY];
    }
    return authentication ? [...requested, AUTHENTICATION_CAPABILITY] : requested;
  }

  // Sends one qualification ping and resolves with the echoed payload. A
  // worker error frame in reply ends the connection.
  ping(payload, { timeoutMs: requestTimeoutMs = this.#options.requestTimeoutMs } = {}) {
    let built;
    try {
      timeoutMs('timeoutMs', requestTimeoutMs);
      // Validated as the original message, then sent like any other request.
      pingMessage(0, payload);
      built = payload === undefined ? {} : { payload };
    } catch (err) {
      return Promise.reject(unsent(new NativeWorkerError('invalid_request', err.message, { cause: err })));
    }
    return this.#enqueue({
      type: 'ping',
      fields: built,
      label: (id) => `qualification ping ${id}`,
      read: (message, id) => readPingReply(message, id),
      requestTimeoutMs,
      fatalWorkerErrors: true,
      consume: (echoed, entry) => ({ id: entry.id, payload: echoed, roundTripMs: performance.now() - entry.started }),
    });
  }

  /**
   * Carries one request (`job_submit`, `job_query`, `job_status`,
   * `job_cancel`, `job_abandon`, `job_release`, `job_proceed`, `job_registration`,
   * `job_report`, `result_read`, `result_release`, `engine_query`,
   * `engine_drain` or `engine_shutdown`; with the recovery capability also
   * `recovery_view`, `recovery_obligations`, `recovery_result`, `read_query`
   * and `read_release`) and resolves with what `consume` returns for the
   * worker's validated reply fields (the fields themselves by default). The
   * reply stays charged to its decoding allowance until `consume` has
   * finished with it, so `consume` is where a caller takes what it keeps.
   *
   * `owner`, the owner token of the job, read or result the request names,
   * makes a request of a protected class protected; without it the request
   * is ordinary. With `raw: true` (a `result_read` or `report_read`), a page is not decoded:
   * `consume({ payload, id })` receives its counted frame payload and the
   * exchange id, and the page stays held until `consume` has finished.
   * `onWrite` is called as the request's frame is handed to the writer.
   * `beforeWrite`, for new work, is called just before its frame would be
   * written, once it holds no queue position any longer: returning an error
   * refuses the request unsent with that error instead, so a caller can take
   * what an acceptance needs only when the request is actually written.
   *
   * A worker refusal of the request, such as `capacity_reached` or
   * `unknown_job`, rejects with WorkerErrorResponse and leaves the
   * connection usable; a malformed or uncorrelated reply ends it. A request
   * refused before it was written (busy new work, a fenced or failed
   * connection, an invalid request) rejects with a NativeWorkerError whose
   * `sent` is false: the worker never saw it.
   */
  jobRequest(type, fields = {}, {
    timeoutMs: requestTimeoutMs = this.#options.requestTimeoutMs, owner, consume, raw = false, onWrite, beforeWrite,
  } = {}) {
    if (this.#state === 'ready' && !this.#jobs) {
      return Promise.reject(unsent(new NativeWorkerError('capability_unavailable', 'the worker did not grant the job capability')));
    }
    if (this.#state === 'ready' && RECOVERY_REQUESTS.includes(type) && !this.#recovery) {
      return Promise.reject(unsent(new NativeWorkerError('capability_unavailable', 'the worker did not grant the recovery capability')));
    }
    if (this.#state === 'ready' && SENSITIVE.has(type) && !this.#authentication) {
      return Promise.reject(unsent(new NativeWorkerError('capability_unavailable', 'the worker did not grant the authentication capability')));
    }
    let request = fields;
    try {
      timeoutMs('timeoutMs', requestTimeoutMs);
      if (owner !== undefined) {
        if (!isCanonicalDecimal(owner)) throw new TypeError('owner must be a canonical decimal owner token');
        request = { ...fields, owner };
      }
      if (consume !== undefined && typeof consume !== 'function') throw new TypeError('consume must be a function');
      if (raw && !RAW_PAGES.has(type)) throw new TypeError('only a result or report page is consumed raw');
      if (beforeWrite !== undefined && (typeof beforeWrite !== 'function' || !NEW_WORK.has(type))) {
        throw new TypeError('beforeWrite must be a function, and only new work takes one');
      }
    } catch (err) {
      return Promise.reject(unsent(new NativeWorkerError('invalid_request', err.message, { cause: err })));
    }
    return this.#enqueue({
      type,
      fields: request,
      owner,
      raw,
      onWrite,
      beforeWrite,
      label: (id) => `job request ${id} (${type})`,
      read: (message, id, expectation) => readJobReply(message, expectation),
      requestTimeoutMs,
      fatalWorkerErrors: false,
      consume: consume ?? ((reply) => reply),
    });
  }

  /**
   * Stops admitting new work for good (retirement's local fence): new work
   * still waiting here, never written, is refused as not sent, and any
   * later new work at once. Work already accepted keeps its control,
   * status, retrieval and release.
   */
  fence() {
    if (this.#fenced) return;
    this.#fenced = true;
    const waiting = this.#queues.new.splice(0);
    for (const entry of waiting) {
      this.#unkey(entry);
      this.#settleUnsent(entry, new NativeWorkerError('fenced', 'the native session stopped admitting new work'));
    }
  }

  // The exchange class of a request: retirement, protected (presenting its
  // owner) or ordinary. Without correlated exchanges every request is one
  // exchange of the original contract.
  #classOf(type, owner) {
    if (!this.#correlated) return 'ordinary';
    if (type === 'engine_shutdown' && this.#jobs) return 'retirement';
    if (owner !== undefined && CONTROL_REQUESTS.has(type)) return 'control';
    if (owner !== undefined && this.#authentication && AUTHENTICATION_CONTROL.has(type)) return 'control';
    if (owner !== undefined && BULK_REQUESTS.has(type) && (type !== 'recovery_result' || this.#recovery)) return 'bulk';
    return 'ordinary';
  }

  static #keyOf(type, fields) {
    // Issuances share the submission sequence, so they stay ordered with it.
    if (type === 'job_submit' || ISSUANCE_REQUESTS.has(type)) return 'submission';
    if (JOB_KEYED.has(type) && fields.job_id !== undefined) return `job:${fields.job_id}`;
    if (READ_KEYED.has(type) && fields.read_id !== undefined) return `read:${fields.read_id}`;
    if (AUTH_KEYED.has(type) && fields.auth_id !== undefined) return `auth:${fields.auth_id}`;
    return null;
  }

  #enqueue(spec) {
    if (this.#state !== 'ready') return Promise.reject(unsent(this.#unavailableError()));
    const cls = this.#classOf(spec.type, spec.owner);
    const lane = cls === 'ordinary' ? (NEW_WORK.has(spec.type) ? 'new' : 'query') : cls;
    const entry = {
      ...spec,
      cls,
      lane,
      key: NativeWorkerConnection.#keyOf(spec.type, spec.fields),
      body: null,
      frame: null,
      expectation: null,
      callerCharge: 0,
      decodedCharge: 0,
      budget: cls === 'ordinary' ? 'ordinary' : 'protected',
      id: null,
      timer: null,
      started: 0,
      state: 'waiting',
      resolve: null,
      reject: null,
    };
    if (lane === 'new') {
      // New work waits as its encoded frame; its caller's objects are charged
      // to the N8 allowance until it is answered.
      if (this.#fenced) {
        return Promise.reject(unsent(new NativeWorkerError('fenced', 'the native session stopped admitting new work')));
      }
      try {
        entry.body = encodeRequestBody(spec.type, spec.fields);
      } catch (err) {
        return Promise.reject(unsent(new NativeWorkerError('invalid_request', err.message, { cause: err })));
      }
      const charge = NODE_COMMUNICATION.decodedCharge * entry.body.length;
      if (this.#newWaiting >= NODE_COMMUNICATION.newWorkWaiting
        || this.#callerCharged + charge > NODE_COMMUNICATION.newWorkCallers) {
        return Promise.reject(unsent(new NativeWorkerError('busy', 'native new work is waiting at its bound')));
      }
      entry.expectation = requestExpectation(spec.type, null, spec.fields);
      entry.fields = null;
      entry.callerCharge = charge;
      this.#callerCharged += charge;
      this.#newWaiting += 1;
      this.#peak('newWaiting', this.#newWaiting);
      this.#peak('callerCharged', this.#callerCharged);
    }
    const answer = new Promise((resolve, reject) => {
      entry.resolve = resolve;
      entry.reject = reject;
    });
    this.#queues[lane].push(entry);
    if (entry.key !== null) {
      const keyed = this.#keyed.get(entry.key);
      if (keyed) keyed.push(entry);
      else this.#keyed.set(entry.key, [entry]);
    }
    this.#pump();
    return answer;
  }

  #peak(name, value) {
    if (value > this.#peaks[name]) this.#peaks[name] = value;
  }

  #unkey(entry) {
    if (entry.key === null) return;
    const keyed = this.#keyed.get(entry.key);
    if (!keyed) return;
    const at = keyed.indexOf(entry);
    if (at >= 0) keyed.splice(at, 1);
    if (keyed.length === 0) this.#keyed.delete(entry.key);
  }

  #available(cls) {
    if (!this.#correlated) {
      return this.#held.ordinary + this.#held.bulk + this.#held.control + this.#held.retirement === 0;
    }
    return this.#held[cls] < EXCHANGES[cls];
  }

  // The first request of `lane` whose earlier requests of the same job, read
  // or submission sequence have all been written.
  #headOf(lane) {
    for (const entry of this.#queues[lane]) {
      if (entry.key === null || this.#keyed.get(entry.key)[0] === entry) return entry;
    }
    return null;
  }

  // The next request to write: retirement first; then the highest class
  // with credit and a ready request, except that a lower one passed over
  // FAIRNESS times is served once; ordinary lanes take turns.
  #select() {
    if (this.#available('retirement')) {
      const retiring = this.#headOf('retirement');
      if (retiring) return retiring;
    }
    const ready = {};
    for (const cls of CLASS_ORDER) {
      if (!this.#available(cls)) continue;
      if (cls === 'ordinary') {
        const query = this.#headOf('query');
        const fresh = this.#headOf('new');
        if (query && fresh) ready.ordinary = this.#laneTurn === 'query' ? query : fresh;
        else ready.ordinary = query ?? fresh;
      } else {
        ready[cls] = this.#headOf(cls);
      }
    }
    const waiting = CLASS_ORDER.filter((cls) => ready[cls]);
    if (waiting.length === 0) return null;
    const overdue = [...waiting].reverse().find((cls) => this.#passed[cls] >= FAIRNESS);
    const chosen = overdue ?? waiting[0];
    for (const cls of waiting) {
      if (cls === chosen) this.#passed[cls] = 0;
      else if (CLASS_ORDER.indexOf(cls) > CLASS_ORDER.indexOf(chosen)) this.#passed[cls] += 1;
    }
    const entry = ready[chosen];
    if (chosen === 'ordinary') this.#laneTurn = entry.lane === 'query' ? 'new' : 'query';
    return entry;
  }

  // Writes the next request if the writer is free: one frame at a time, the
  // exchange id bound as it is written.
  #pump() {
    while (this.#writing === null && (this.#state === 'ready' || this.#state === 'closing')) {
      const entry = this.#select();
      if (entry === null) return;
      const queue = this.#queues[entry.lane];
      queue.splice(queue.indexOf(entry), 1);
      this.#unkey(entry);
      if (entry.beforeWrite !== undefined) {
        let refusal;
        try {
          refusal = entry.beforeWrite();
        } catch (err) {
          refusal = err;
        }
        if (refusal != null) {
          this.#settleUnsent(entry, refusal);
          continue;
        }
      }
      let body = entry.body;
      if (body === null) {
        try {
          body = encodeRequestBody(entry.type, entry.fields);
        } catch (err) {
          this.#settleUnsent(entry, new NativeWorkerError('invalid_request', err.message, { cause: err }));
          continue;
        }
        entry.expectation = requestExpectation(entry.type, null, entry.fields);
        entry.fields = null;
      } else {
        this.#newWaiting -= 1;
      }
      const id = this.#nextId;
      this.#nextId += 1;
      entry.id = id;
      entry.expectation.id = id;
      entry.body = null;
      const frame = requestFrame(body, id);
      if (SENSITIVE.has(entry.type)) {
        body.fill(0);
        entry.frame = frame;
      }
      this.#held[entry.cls] += 1;
      this.#peak(entry.cls, this.#held[entry.cls]);
      entry.state = 'writing';
      entry.started = performance.now();
      this.#outstanding.set(id, entry);
      this.#writing = entry;
      // A late reply would leave the session's exchanges unknown, so a
      // timeout ends the connection.
      entry.timer = setTimeout(() => this.#fail(new NativeWorkerError(
        'request_timeout',
        `no reply to ${entry.label(id)} within ${entry.requestTimeoutMs} ms`,
      )), entry.requestTimeoutMs);
      try {
        entry.onWrite?.();
      } catch {
        // An observer's failure is the observer's own.
      }
      this.#child.stdin.write(frame, (err) => this.#written(entry, err));
    }
  }

  // The stream took the frame, or failed. Taken is not answered: the
  // exchange stays held until its reply.
  #written(entry, err) {
    if (this.#writing === entry) this.#writing = null;
    // The stream is done with the frame, whether it took it or failed.
    entry.frame?.fill(0);
    entry.frame = null;
    if (err) {
      this.#onStreamError(err);
      return;
    }
    this.#framesWritten += 1;
    if (entry.state === 'writing') entry.state = 'sent';
    this.#pump();
  }

  #releaseExchange(cls) {
    this.#held[cls] -= 1;
  }

  #settleUnsent(entry, error) {
    // Waiting new work holds its encoded body until it is written.
    if (SENSITIVE.has(entry.type)) entry.body?.fill(0);
    entry.body = null;
    if (entry.callerCharge > 0) {
      this.#callerCharged -= entry.callerCharge;
      entry.callerCharge = 0;
      if (entry.lane === 'new' && entry.state === 'waiting') this.#newWaiting -= 1;
    }
    entry.state = 'done';
    entry.reject(unsent(error));
  }

  // The caller's allowance for waiting new work ends with its answer.
  #answered(entry) {
    if (entry.callerCharge > 0) {
      this.#callerCharged -= entry.callerCharge;
      entry.callerCharge = 0;
    }
  }

  // What a deadline-bounded close keeps after its graceful wait: the SIGTERM
  // and SIGKILL steps, each waiting for the exit.
  get terminationReserveMs() {
    return this.#options.terminateTimeoutMs + this.#options.killTimeoutMs;
  }

  // Closes the worker's input so it exits at end of input, then escalates.
  // Resolves only once the process has actually exited; safe to call repeatedly.
  // With `deadline` (on performance.now()), the graceful wait lasts until the
  // deadline less `terminationReserveMs`, so the escalation ends by it; the
  // first close that starts termination fixes its steps, and no later call
  // extends them. If exit was not confirmed by the SIGKILL step, calls reject
  // with termination_unconfirmed until the process is seen to exit; later
  // calls then resolve with that exit, marked `lateExit`.
  close({ deadline } = {}) {
    if (deadline !== undefined && !Number.isFinite(deadline)) {
      return Promise.reject(new TypeError('deadline must be a performance.now() time'));
    }
    if (deadline !== undefined && this.#termination === null) {
      this.#closeDeadline = Math.min(this.#closeDeadline ?? Infinity, deadline);
    }
    this.#closing ??= (async () => {
      if (this.#state === 'ready') this.#state = 'closing';
      this.#abandon(new NativeWorkerError('closed', 'the native worker connection was closed'));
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
        this.#reader.end();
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

  // One frame at a time: each complete frame is routed before the next is
  // read, so nothing accumulates per chunk.
  #onData(chunk) {
    if (!this.#isActive()) return;
    const reader = this.#reader;
    try {
      reader.feed(chunk);
    } catch (err) {
      this.#fail(new NativeWorkerError('protocol_error', `invalid worker output: ${err.message}`, { cause: err }));
      return;
    }
    for (;;) {
      if (!this.#isActive() || this.#reader !== reader) return;
      let payload;
      try {
        payload = reader.next();
      } catch (err) {
        this.#fail(this.#state === 'starting'
          ? handshakeError(err)
          : new NativeWorkerError('protocol_error', `invalid worker output: ${err.message}`, { cause: err }));
        return;
      }
      if (payload === null) return;
      if (this.#state === 'starting') this.#onHandshake(payload);
      else this.#onFrame(payload);
    }
  }

  // Routes one reply frame to its exchange by its envelope alone. An answer
  // to no outstanding exchange (unsolicited, stale or duplicate) leaves the
  // session's exchanges unknown and ends the connection; nothing guesses
  // whose reply it was.
  #onFrame(payload) {
    let envelope;
    try {
      envelope = scanEnvelope(payload);
    } catch (err) {
      this.#fail(new NativeWorkerError('protocol_error', `invalid worker output: ${err.message}`, { cause: err }));
      return;
    }
    const id = routedId(envelope.id);
    if (id === undefined) {
      this.#fail(new NativeWorkerError('protocol_error', `worker reply id ${envelope.id} is not a valid exchange id`));
      return;
    }
    if (id === null) {
      this.#onUncorrelated(envelope, payload);
      return;
    }
    const entry = this.#outstanding.get(id);
    if (!entry) {
      // With nothing outstanding the frame is unsolicited; otherwise it
      // names an exchange other than those awaiting replies.
      this.#fail(this.#outstanding.size === 0
        ? new NativeWorkerError('unexpected_message', `worker sent "${envelope.type}" with no request outstanding`)
        : new NativeWorkerError('protocol_error', `worker sent "${envelope.type}" for exchange ${id}, which is not outstanding`, {
          cause: new WorkerProtocolError('correlation_mismatch', `reply id ${id} matches no outstanding exchange`),
        }));
      return;
    }
    this.#outstanding.delete(id);
    clearTimeout(entry.timer);
    entry.state = 'received';
    if (entry.raw && envelope.type === RAW_PAGES.get(entry.type)) {
      // The page leaves its exchange for its consumer as the counted frame
      // it is; it is held until the consumer has finished with it.
      this.#releaseExchange(entry.cls);
      this.#answered(entry);
      this.#pagesHeld += 1;
      this.#peak('pagesHeld', this.#pagesHeld);
      this.#consume(entry, { payload, id }, () => { this.#pagesHeld -= 1; });
      this.#pump();
      return;
    }
    this.#decodeOrPark(entry, payload);
  }

  // A frame naming no exchange: a refusal of one exchange (`exchange`), or
  // the session's terminal error.
  #onUncorrelated(envelope, payload) {
    let message;
    try {
      message = decodeMessage(payload);
    } catch (err) {
      this.#fail(new NativeWorkerError('protocol_error', `invalid worker output: ${err.message}`, { cause: err }));
      return;
    }
    const valid = message.type === 'error' && typeof message.code === 'string' && typeof message.message === 'string';
    const exchange = this.#correlated ? routedId(envelope.exchange) : null;
    if (valid && exchange !== null && exchange !== undefined) {
      const entry = this.#outstanding.get(exchange);
      if (!entry) {
        this.#fail(new NativeWorkerError('protocol_error', `worker refused exchange ${exchange}, which is not outstanding`));
        return;
      }
      // Refused unbuilt for want of an exchange: nothing of it was done.
      this.#outstanding.delete(exchange);
      clearTimeout(entry.timer);
      this.#releaseExchange(entry.cls);
      this.#answered(entry);
      entry.state = 'done';
      const refusal = new WorkerErrorResponse({ code: message.code, message: message.message, id: exchange });
      refusal.refused = true;
      entry.reject(refusal);
      this.#pump();
      return;
    }
    // Under the original contract every reply names its request, so an
    // id-less error while one is outstanding cannot be attributed to it.
    if (valid && !this.#correlated && this.#outstanding.size > 0) {
      this.#fail(new NativeWorkerError('protocol_error', `worker sent an error naming no request: ${message.code}`, {
        cause: new WorkerProtocolError('correlation_mismatch', 'error id null does not match the outstanding request'),
      }));
      return;
    }
    if (valid) {
      this.#fail(new NativeWorkerError('worker_error', `the worker ended the session: ${message.code}: ${message.message}`, {
        cause: new WorkerErrorResponse(message),
      }));
      return;
    }
    this.#fail(new NativeWorkerError('unexpected_message', `worker sent "${message.type}" for no exchange`));
  }

  // Decodes a reply within its allowance, or leaves it undecoded in its
  // exchange (which stays held) until the allowance has room.
  #decodeOrPark(entry, payload) {
    const budget = entry.budget;
    const charge = NODE_COMMUNICATION.decodedCharge * payload.length;
    const limit = budget === 'ordinary' ? NODE_COMMUNICATION.ordinaryDecoded : NODE_COMMUNICATION.protectedDecoded;
    if (this.#parked[budget].length > 0 || this.#decodedCharged[budget] + charge > limit) {
      entry.parked = payload;
      this.#parked[budget].push(entry);
      this.#peak(budget === 'ordinary' ? 'parkedOrdinary' : 'parkedProtected', this.#parked[budget].length);
      return;
    }
    this.#decode(entry, payload, charge);
  }

  #decode(entry, payload, charge) {
    const budget = entry.budget;
    this.#decodedCharged[budget] += charge;
    entry.decodedCharge = charge;
    this.#peak(budget === 'ordinary' ? 'decodedOrdinary' : 'decodedProtected', this.#decodedCharged[budget]);
    let message;
    try {
      message = decodeMessage(payload);
    } catch (err) {
      if (SENSITIVE.has(entry.type)) payload.fill(0);
      this.#uncharge(entry);
      this.#failWith(entry, new NativeWorkerError('protocol_error', `${entry.label(entry.id)} failed: ${err.message}`, { cause: err }));
      return;
    }
    // Decoded: the frame is no longer held, and the exchange's credit returns.
    // A sensitive reply's frame is cleared; its decoded strings are not
    // clearable (immutable JavaScript strings).
    if (SENSITIVE.has(entry.type)) payload.fill(0);
    this.#releaseExchange(entry.cls);
    this.#answered(entry);
    let value;
    try {
      value = entry.read(message, entry.id, entry.expectation);
    } catch (err) {
      const rejected = err instanceof WorkerErrorResponse;
      this.#uncharge(entry);
      if (rejected && !entry.fatalWorkerErrors) {
        entry.state = 'done';
        entry.reject(err);
        this.#pump();
        return;
      }
      const code = rejected ? 'worker_error' : 'protocol_error';
      this.#failWith(entry, new NativeWorkerError(code, `${entry.label(entry.id)} failed: ${err.message}`, { cause: err }));
      return;
    }
    this.#consume(entry, value, () => this.#uncharge(entry));
    this.#pump();
  }

  // Hands the reply to its caller's consume; what it holds is released once
  // consume has finished, whether it succeeded or not.
  #consume(entry, value, release) {
    entry.state = 'consuming';
    let consumed;
    try {
      consumed = Promise.resolve(entry.consume(value, entry));
    } catch (err) {
      consumed = Promise.reject(err);
    }
    consumed.then(
      (out) => {
        entry.state = 'done';
        release();
        entry.resolve(out);
      },
      (err) => {
        entry.state = 'done';
        release();
        entry.reject(err);
      },
    );
  }

  #uncharge(entry) {
    if (entry.decodedCharge === 0) return;
    this.#decodedCharged[entry.budget] -= entry.decodedCharge;
    entry.decodedCharge = 0;
    this.#drainParked(entry.budget);
  }

  // Decodes the replies that waited, oldest first, while they fit.
  #drainParked(budget) {
    const limit = budget === 'ordinary' ? NODE_COMMUNICATION.ordinaryDecoded : NODE_COMMUNICATION.protectedDecoded;
    const parked = this.#parked[budget];
    while (parked.length > 0 && this.#isActive()) {
      const entry = parked[0];
      const charge = NODE_COMMUNICATION.decodedCharge * entry.parked.length;
      if (this.#decodedCharged[budget] + charge > limit) return;
      parked.shift();
      const payload = entry.parked;
      entry.parked = null;
      this.#decode(entry, payload, charge);
    }
  }

  #onHandshake(payload) {
    let message;
    try {
      message = decodeMessage(payload);
    } catch (err) {
      this.#fail(handshakeError(err));
      return;
    }
    this.#onMessage(message);
  }

  #onMessage(message) {
    if (this.#state === 'starting') {
      try {
        this.#identity = readHelloReply(message, { capabilities: this.#requestedCapabilities() });
      } catch (err) {
        this.#fail(handshakeError(err));
        return;
      }
      this.#correlated = this.#identity.capabilities?.includes(CORRELATED_CAPABILITY) === true;
      const { qualifyJobs, production, host } = this.#options;
      if (qualifyJobs || production || host) {
        if (!this.#identity.capabilities.includes(JOB_CAPABILITY)) {
          this.#fail(new NativeWorkerError('capability_unavailable', 'the worker did not grant the job capability'));
          return;
        }
        this.#jobs = true;
        if (production || host || qualifyJobs.recovery) {
          if (!this.#identity.capabilities.includes(RECOVERY_CAPABILITY)) {
            this.#fail(new NativeWorkerError('capability_unavailable', 'the worker did not grant the recovery capability'));
            return;
          }
          this.#recovery = true;
        }
        this.#authentication = this.#correlated && this.#identity.capabilities.includes(AUTHENTICATION_CAPABILITY);
      }
      clearTimeout(this.#startupTimer);
      this.#startupTimer = null;
      this.#state = 'ready';
      this.#startup.resolve();
    }
  }

  /**
   * Settles every request still held here exactly once, as its fate is
   * known: one never written was not sent (`sent: false`, nothing of it
   * reached the worker); one written, being written, or answered but not yet
   * decoded may have been received and acted on, and is rejected with
   * `error` alone, never with a guessed answer. A reply already being
   * consumed finishes on its own.
   */
  #abandon(error) {
    for (const lane of Object.keys(this.#queues)) {
      for (const entry of this.#queues[lane].splice(0)) {
        this.#settleUnsent(entry, new NativeWorkerError('not_sent', `${entry.label('-')} was never sent: ${error.message}`, { cause: error }));
      }
    }
    this.#keyed.clear();
    const sent = [...this.#outstanding.values(), ...this.#parked.ordinary, ...this.#parked.protected];
    this.#outstanding.clear();
    this.#parked.ordinary.length = 0;
    this.#parked.protected.length = 0;
    this.#writing = null;
    for (const entry of sent) {
      clearTimeout(entry.timer);
      if (SENSITIVE.has(entry.type)) entry.parked?.fill(0);
      entry.parked = null;
      this.#answered(entry);
      entry.state = 'done';
      entry.reject(error);
    }
    this.#held = { ordinary: 0, bulk: 0, control: 0, retirement: 0 };
  }

  // Ends the connection with `error`, which `entry`, already taken from its
  // exchange, shares with every other request still held.
  #failWith(entry, error) {
    entry.state = 'done';
    this.#answered(entry);
    entry.reject(error);
    this.#fail(error);
  }

  // Ends the connection after the first failure; later failures are consequences.
  #fail(error) {
    if (!this.#isActive()) return;
    const starting = this.#state === 'starting';
    this.#failure = error;
    this.#state = 'failed';
    clearTimeout(this.#startupTimer);
    this.#startupTimer = null;
    // The stream position is unknown: whatever of a frame was read is dropped.
    this.#reader = new FrameReader();
    this.#abandon(error);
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
    const graceful = this.#closeDeadline === null
      ? gracefulExitTimeoutMs
      : Math.max(0, Math.floor(this.#closeDeadline - this.terminationReserveMs - performance.now()));
    let escalation = 'none';
    if (this.#options.host) {
      // The host is never signalled: ending the channel ends the session,
      // and the host closes it once its session has ended.
      if (!this.#exit) this.#child.stdin.end();
      if (!this.#exit && !(await settlesWithin(this.#exited, graceful + terminateTimeoutMs + killTimeoutMs))) {
        const error = new NativeWorkerError('session_end_unconfirmed', 'the native host did not close the session channel');
        this.#awaitingLateExit = true;
        throw error;
      }
      return this.#finishTermination({ escalation });
    }
    if (!this.#exit) {
      this.#child.stdin.end();
      if (!(await settlesWithin(this.#exited, graceful))) {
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
// connection to it remains; a later session needs the new generation. Until
// that exit is confirmed, however late, no other session of the same database
// path starts (`database_unreleased`), and `nativeDatabaseReleased(path)`
// resolves only after it.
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
    ...NATIVE_WORKER_DEFAULTS, leadingArgs: [], hooks: undefined, qualifyJobs: false, production: false,
    authentication: false, ...options,
  };
  const { qualifyJobs, production } = settings;
  if (typeof settings.authentication !== 'boolean' || (settings.authentication && !qualifyJobs && !production)) {
    throw new TypeError('authentication must be a boolean, and is asked for only by a job composition');
  }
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
  const databasePath = (settings.production || settings.qualifyJobs)?.database?.path;
  const fenced = databasePath === undefined ? null : path.resolve(databasePath);
  if (fenced !== null && unreleased.has(fenced)) {
    throw new NativeWorkerError(
      'database_unreleased',
      `a native session of ${fenced} has not confirmed its exit, so no other session of it may start`,
    );
  }
  const connection = new NativeWorkerConnection(executable, settings);
  if (fenced !== null) {
    unreleased.set(fenced, connection.exited);
    connection.exited.then(() => {
      if (unreleased.get(fenced) === connection.exited) unreleased.delete(fenced);
    });
  }
  try {
    await connection.start();
  } catch (err) {
    // A spawn that threw created no process, which no exit will ever end.
    if (fenced !== null && connection.pid === undefined && unreleased.get(fenced) === connection.exited) {
      unreleased.delete(fenced);
    }
    throw err;
  }
  return connection;
}

/**
 * Connects this process, launched as the frontend of the Rust-led deployment
 * (`creatorcrate-native-worker --serve`), to its native host over the
 * inherited channel descriptor the host names in
 * `CREATORCRATE_NATIVE_CHANNEL_FD`, and resolves once the handshake has been
 * validated. The session is the host's production composition with typed
 * authentication: `jobs`, `recovery`, `correlated` and `authentication` must
 * all be granted. The host owns the installation, the database and both
 * processes' lifetimes: `close()` ends the channel and waits for the host to
 * close it, and never signals the host. Timeouts and `stderrLimitBytes` are
 * as for `startNativeWorker`.
 */
export async function connectNativeHost(options = {}) {
  const fd = options.fd ?? Number(process.env[NATIVE_CHANNEL_VARIABLE]);
  if (!Number.isSafeInteger(fd) || fd < 3) {
    throw new NativeWorkerError('host_unavailable', `this process was not launched by the native host (${NATIVE_CHANNEL_VARIABLE} is not a channel descriptor)`);
  }
  const settings = {
    ...NATIVE_WORKER_DEFAULTS, ...options, leadingArgs: [], hooks: undefined, qualifyJobs: false, production: false,
    authentication: true, host: { fd },
  };
  for (const name of ['startupTimeoutMs', 'requestTimeoutMs', 'gracefulExitTimeoutMs', 'terminateTimeoutMs', 'killTimeoutMs']) {
    timeoutMs(name, settings[name]);
  }
  const connection = new NativeWorkerConnection('native host', settings);
  await connection.start();
  if (!connection.jobs || !connection.recovery || !connection.correlated || !connection.authentication) {
    await connection.close().catch(() => {});
    throw new NativeWorkerError('capability_unavailable', 'the native host did not grant its production composition with authentication');
  }
  return connection;
}

// The database paths of sessions whose exit is not yet confirmed, each with
// that session's exit. A session that may still hold a connection to a
// database fences it against another session and against its replacement.
const unreleased = new Map();

/**
 * Resolves once no native session of the database at `databasePath` may
 * still hold a connection to it: at once if none was started, otherwise when
 * its exit is confirmed. Nothing may replace or restore that database before.
 */
export function nativeDatabaseReleased(databasePath) {
  return (unreleased.get(path.resolve(databasePath)) ?? Promise.resolve()).then(() => undefined);
}
