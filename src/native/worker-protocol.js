// Node side of the private protocol spoken by the bundled Rust worker
// (native/creatorcrate-native/src/protocol.rs) over its stdin and stdout.
// This module only encodes, decodes and validates messages; it never spawns,
// supervises or schedules the worker, and nothing in production imports it.
//
// Frame: 4-byte big-endian payload length, then that many bytes of UTF-8 JSON
// holding one object with a string `type`. The worker writes diagnostics only
// to stderr, so stdout can be decoded as frames without filtering.
//
// Job requests need the `jobs` capability, requested in `hello` and granted
// only by the worker's job-qualification and production compositions. The records-only
// recovery requests need the `recovery` capability as well, granted only by
// the recovery qualification and production compositions. The worker owns every job and
// recovery decision; these helpers only shape requests and check that replies
// are well-formed and correlated.
//
// Protocol 2 adds the execution gate of the production composition: a job
// reply may carry `gate`, and `job_proceed` declares a waiting job's
// specification with its first page, delivers its pages and authorizes its
// execution. A waiting gate reports `bytes` and `paths` once declared. A running job of any
// composition may also wait at its gate for a registration round
// (`registration`), and `job_registration` reports how the attempt ended.
// A transitional legacy body of the production composition executes in
// Node.js only once its job reports `executing` at its gate; `job_report`
// reports its progress and outcome, which the gate then reports as
// `reported` until the job settles.

export const WORKER_PROTOCOL = Object.freeze({
  // Must equal PROTOCOL_VERSION in protocol.rs; only the exact version is spoken.
  version: 2,
  headerBytes: 4,
  // Must equal MAX_MESSAGE_BYTES in protocol.rs; applies in both directions.
  maxMessageBytes: 64 * 1024,
  workerName: 'creatorcrate-native-worker',
});

export const JOB_CAPABILITY = 'jobs';
export const RECOVERY_CAPABILITY = 'recovery';
// Request type -> reply type.
const JOB_REQUESTS = new Map([
  ['job_submit', 'job'],
  ['job_query', 'job'],
  ['job_cancel', 'job'],
  ['job_release', 'job'],
  ['job_proceed', 'job'],
  ['job_registration', 'job'],
  ['job_report', 'job'],
  ['engine_query', 'engine'],
  ['engine_drain', 'engine'],
  ['engine_shutdown', 'engine'],
  ['recovery_view', 'recovery_view'],
  ['recovery_obligations', 'recovery_obligations'],
  ['recovery_result', 'recovery_result'],
]);
export const RECOVERY_REQUESTS = Object.freeze(['recovery_view', 'recovery_obligations', 'recovery_result']);

const MAX_REQUEST_ID = Number.MAX_SAFE_INTEGER;
const { headerBytes, maxMessageBytes } = WORKER_PROTOCOL;
const utf8 = new TextDecoder('utf-8', { fatal: true });
// The only spelling of an identifier the worker writes: a JSON number it
// reads as an unsigned integer. Checked against the source text because
// JSON.parse rounds, for example, 9007199254740990.5 to an exact integer and
// reads 1.0 and 1e0 as 1.
const INTEGER_SOURCE = /^(?:0|[1-9][0-9]*)$/;
// Top-level identifier fields and the message types that define them; on any
// other type (notably `hello`) such a field is unknown and must be ignored.
const IDENTIFIER_FIELDS = new Map([
  ['id', new Set(['ping', 'pong', 'error', 'job', 'engine', ...RECOVERY_REQUESTS])],
  ['job_id', new Set(['job', 'recovery_result'])],
]);
const DIGEST = /^[0-9a-f]{32}$/;
const GATE_TOKEN = /^[0-9a-f]{32}$/;
const JOB_STATES = new Set(['queued', 'running', 'succeeded', 'failed', 'cancelled']);
const ADMISSION_STATES = new Set(['open', 'draining', 'stopping']);

export class WorkerProtocolError extends Error {
  constructor(code, message) {
    super(message);
    this.name = 'WorkerProtocolError';
    this.code = code;
  }
}

// An error frame sent by the worker, as opposed to a violation detected here.
export class WorkerErrorResponse extends Error {
  constructor({ code, message, id }) {
    super(`worker error ${code}: ${message}`);
    this.name = 'WorkerErrorResponse';
    this.code = code;
    this.id = id;
  }
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isRequestId(value) {
  return Number.isSafeInteger(value) && value >= 0 && value <= MAX_REQUEST_ID;
}

// Native job IDs start at 1.
function isJobId(value) {
  return isRequestId(value) && value > 0;
}

function isCount(value) {
  return Number.isSafeInteger(value) && value >= 0;
}

function assertRequestId(id, what) {
  if (!isRequestId(id)) {
    throw new WorkerProtocolError('malformed_message', `${what} must be an integer from 0 to 2^53-1`);
  }
}

export function encodeFrame(message) {
  if (!isPlainObject(message) || typeof message.type !== 'string') {
    throw new WorkerProtocolError('malformed_message', 'a message must be an object with a string "type"');
  }
  const payload = Buffer.from(JSON.stringify(message), 'utf8');
  if (payload.length > maxMessageBytes) {
    throw new WorkerProtocolError(
      'message_too_large',
      `message of ${payload.length} bytes exceeds the ${maxMessageBytes}-byte limit`,
    );
  }
  const frame = Buffer.allocUnsafe(headerBytes + payload.length);
  frame.writeUInt32BE(payload.length, 0);
  payload.copy(frame, headerBytes);
  return frame;
}

// Copies as much of `chunk` from `offset` as fits after `filled`; returns the count.
function copyInto(target, filled, chunk, offset) {
  const count = Math.min(target.length - filled, chunk.length - offset);
  target.set(chunk.subarray(offset, offset + count), filled);
  return count;
}

// Incremental decoder for the worker's stdout. Chunks may split or combine
// frames arbitrarily. An unfinished frame is copied into a fixed header buffer
// and then into a payload buffer of exactly the declared length, so the decoder
// never keeps a view of a caller's chunk and retains at most one header plus one
// maximum-size payload between pushes. A declared length over the limit is
// rejected as soon as the four header bytes are available, before any payload
// byte is copied. Any error leaves the decoder failed, because the stream
// position is no longer known.
export class FrameDecoder {
  #header = Buffer.alloc(headerBytes);
  #headerFilled = 0;
  #payload = null;
  #payloadFilled = 0;
  #failure = null;

  push(chunk) {
    this.#assertUsable();
    const messages = [];
    let offset = 0;
    while (offset < chunk.length) {
      if (this.#payload === null) {
        const copied = copyInto(this.#header, this.#headerFilled, chunk, offset);
        this.#headerFilled += copied;
        offset += copied;
        if (this.#headerFilled < headerBytes) break;
        const length = this.#header.readUInt32BE(0);
        if (length > maxMessageBytes) {
          this.#fail('message_too_large', `frame of ${length} bytes exceeds the ${maxMessageBytes}-byte limit`);
        }
        this.#payload = Buffer.alloc(length);
        this.#payloadFilled = 0;
      }
      const copied = copyInto(this.#payload, this.#payloadFilled, chunk, offset);
      this.#payloadFilled += copied;
      offset += copied;
      if (this.#payloadFilled < this.#payload.length) break;
      const payload = this.#payload;
      this.#reset();
      messages.push(this.#parse(payload));
    }
    return messages;
  }

  // Call when the stream ends. Throws if it ended inside a frame.
  end() {
    this.#assertUsable();
    const buffered = this.#headerFilled + this.#payloadFilled;
    if (buffered > 0) {
      this.#fail('truncated_message', `stream ended with ${buffered} bytes of an incomplete frame`);
    }
  }

  #reset() {
    this.#headerFilled = 0;
    this.#payload = null;
    this.#payloadFilled = 0;
  }

  #assertUsable() {
    if (this.#failure) throw this.#failure;
  }

  #fail(code, message) {
    this.#reset();
    this.#failure = new WorkerProtocolError(code, message);
    throw this.#failure;
  }

  #parse(payload) {
    const sources = new WeakMap();
    let message;
    try {
      message = JSON.parse(utf8.decode(payload), function captureIdentifierSource(key, value, context) {
        if (IDENTIFIER_FIELDS.has(key) && typeof value === 'number') {
          if (!sources.has(this)) sources.set(this, new Map());
          sources.get(this).set(key, context.source);
        }
        return value;
      });
    } catch (err) {
      this.#fail('malformed_message', `frame is not valid UTF-8 JSON: ${err.message}`);
    }
    if (!isPlainObject(message) || typeof message.type !== 'string') {
      this.#fail('malformed_message', 'frame is not an object with a string "type"');
    }
    for (const [field, source] of sources.get(message) ?? []) {
      if (IDENTIFIER_FIELDS.get(field).has(message.type) && !INTEGER_SOURCE.test(source)) {
        this.#fail('malformed_message', `frame ${field} ${source} is not written as a non-negative integer`);
      }
    }
    return message;
  }
}

function assertCapabilities(capabilities) {
  if (!Array.isArray(capabilities) || capabilities.some((name) => typeof name !== 'string' || name === '')
    || new Set(capabilities).size !== capabilities.length) {
    throw new WorkerProtocolError('malformed_message', 'capabilities must be an array of distinct non-empty strings');
  }
}

// Without `capabilities` the message is the original handshake.
export function helloMessage(protocol = WORKER_PROTOCOL.version, capabilities = undefined) {
  if (capabilities === undefined) return { type: 'hello', protocol };
  assertCapabilities(capabilities);
  return { type: 'hello', protocol, capabilities: [...capabilities] };
}

// `fields` are passed to the worker unexamined apart from the reserved `type`
// and `id`: the worker validates job requests and decides their outcome.
export function jobRequestMessage(id, type, fields = {}) {
  assertRequestId(id, 'a request id');
  if (!JOB_REQUESTS.has(type)) {
    throw new WorkerProtocolError('malformed_message', `"${type}" is not a job request type`);
  }
  if (!isPlainObject(fields) || Object.hasOwn(fields, 'type') || Object.hasOwn(fields, 'id')) {
    throw new WorkerProtocolError('malformed_message', 'job request fields must be an object without "type" or "id"');
  }
  return { ...fields, type, id };
}

export function pingMessage(id, payload) {
  assertRequestId(id, 'a request id');
  if (payload !== undefined && typeof payload !== 'string') {
    throw new WorkerProtocolError('malformed_message', 'a ping payload must be a string');
  }
  // JSON.stringify escapes a lone surrogate, but the worker rejects the escape.
  if (payload !== undefined && !payload.isWellFormed()) {
    throw new WorkerProtocolError('malformed_message', 'a ping payload must not contain unpaired UTF-16 surrogates');
  }
  return payload === undefined ? { type: 'ping', id } : { type: 'ping', id, payload };
}

// `expectedId` is the outstanding request id, or null while no request id
// applies (the handshake). An error with a null id is uncorrelated and is
// surfaced as is unless `correlated` requires the expected id; an error
// carrying another request's id is a violation.
function throwIfWorkerError(message, expectedId, { correlated = false } = {}) {
  if (message.type !== 'error') return;
  if (typeof message.code !== 'string' || typeof message.message !== 'string'
    || !(message.id === null || isRequestId(message.id))) {
    throw new WorkerProtocolError('malformed_message', 'worker sent a malformed error message');
  }
  if ((correlated || message.id !== null) && message.id !== expectedId) {
    throw new WorkerProtocolError(
      'correlation_mismatch',
      `error id ${message.id} does not match ${expectedId === null ? 'the handshake' : `request id ${expectedId}`}`,
    );
  }
  throw new WorkerErrorResponse(message);
}

// Validates the worker's reply to `hello` and returns its identity. When
// `capabilities` were requested, the identity also lists those granted, which
// must be a subset of the request.
export function readHelloReply(message, { capabilities: requested } = {}) {
  throwIfWorkerError(message, null);
  if (message.type !== 'hello') {
    throw new WorkerProtocolError('handshake_required', `expected "hello" from the worker, received "${message.type}"`);
  }
  if (message.protocol !== WORKER_PROTOCOL.version) {
    throw new WorkerProtocolError(
      'incompatible_protocol',
      `worker protocol ${JSON.stringify(message.protocol)} is not supported; expected protocol ${WORKER_PROTOCOL.version}`,
    );
  }
  const { worker } = message;
  const fields = ['name', 'version', 'target', 'profile'];
  if (!isPlainObject(worker) || fields.some((field) => typeof worker[field] !== 'string' || worker[field] === '')) {
    throw new WorkerProtocolError('malformed_message', 'worker "hello" has no complete identity');
  }
  if (worker.name !== WORKER_PROTOCOL.workerName) {
    throw new WorkerProtocolError('incompatible_protocol', `unexpected worker "${worker.name}"`);
  }
  const identity = { protocol: message.protocol, ...Object.fromEntries(fields.map((f) => [f, worker[f]])) };
  if (requested === undefined) return Object.freeze(identity);
  assertCapabilities(requested);
  const granted = message.capabilities;
  try {
    assertCapabilities(granted);
  } catch {
    throw new WorkerProtocolError('malformed_message', 'worker "hello" has no valid capabilities list');
  }
  const unrequested = granted.find((name) => !requested.includes(name));
  if (unrequested !== undefined) {
    throw new WorkerProtocolError('malformed_message', `worker granted unrequested capability "${unrequested}"`);
  }
  return Object.freeze({ ...identity, capabilities: Object.freeze([...granted]) });
}

// Validates the reply to the ping with `expectedId`; returns the echoed payload.
export function readPingReply(message, expectedId) {
  assertRequestId(expectedId, 'the expected request id');
  throwIfWorkerError(message, expectedId);
  if (message.type !== 'pong') {
    throw new WorkerProtocolError('unsupported_message', `expected "pong", received "${message.type}"`);
  }
  if (!isRequestId(message.id)) {
    throw new WorkerProtocolError('malformed_message', `pong id ${JSON.stringify(message.id)} is not a valid request id`);
  }
  if (message.id !== expectedId) {
    throw new WorkerProtocolError(
      'correlation_mismatch',
      `reply id ${message.id} does not match request id ${expectedId}`,
    );
  }
  if (message.payload !== undefined && typeof message.payload !== 'string') {
    throw new WorkerProtocolError('malformed_message', 'pong payload must be a string');
  }
  return message.payload;
}

// Returns why a `job` reply does not match the worker's reply contract for
// `request`, as [code, reason], or null.
function jobReplyProblem(message, request) {
  const { job_id: jobId, kind, project, state, stop_requested: stopRequested, progress, failure } = message;
  if (!isJobId(jobId)) return ['malformed_message', 'job_id is not an integer from 1 to 2^53-1'];
  if (typeof kind !== 'string' || kind === '') return ['malformed_message', 'kind is not a non-empty string'];
  if (typeof project !== 'string' || project === '') return ['malformed_message', 'project is not a non-empty string'];
  if (!JOB_STATES.has(state)) return ['malformed_message', `state ${JSON.stringify(state)} is not a job state`];
  if (typeof stopRequested !== 'boolean') return ['malformed_message', 'stop_requested is not a boolean'];
  if (stopRequested && state !== 'running') return ['malformed_message', `stop_requested is set on a ${state} job`];
  if (!isPlainObject(progress) || !isCount(progress.completed) || !isCount(progress.total)
    || progress.completed > progress.total) {
    return ['malformed_message', 'progress is not a completed count within its total'];
  }
  if (state === 'failed' ? typeof failure !== 'string' : failure !== undefined) {
    return ['malformed_message', 'failure must be a string exactly when the job failed'];
  }
  // A retained result is reported only once the job is terminal. Each kind
  // defines its own summary; a recovery outcome names its `status`, an
  // `archive_create` or `watermark_create` outcome its operation
  // (crate::generated::summary).
  if (message.result !== undefined
    && (!isPlainObject(message.result) || state === 'queued' || state === 'running'
      || (kind === 'recovery' && typeof message.result.status !== 'string'))) {
    return ['malformed_message', "result must be a terminal job's object, with a string status for recovery"];
  }
  const gateProblem = message.gate === undefined ? null : jobGateProblem(message.gate, state);
  if (gateProblem) return ['malformed_message', gateProblem];
  if (request.type === 'job_submit' && state !== 'queued') {
    return ['malformed_message', `a newly admitted job is reported as ${state}`];
  }
  if (request.type !== 'job_submit' && jobId !== request.job_id) {
    return ['correlation_mismatch', `job_id ${jobId} does not match the requested job ${JSON.stringify(request.job_id)}`];
  }
  if (request.type === 'job_proceed') {
    const proceedProblem = proceededGateProblem(message.gate, request);
    if (proceedProblem) return ['malformed_message', proceedProblem];
  }
  // The report is taken under the worker's lock before the job can act on it.
  if (request.type === 'job_registration' && message.gate?.state !== 'attempted') {
    return ['malformed_message', 'a reported registration is not reported as attempted at its gate'];
  }
  // Taken under the worker's lock, as a registration report is.
  if (request.type === 'job_report') {
    const expected = request.outcome === undefined ? 'executing' : 'reported';
    if (message.gate?.state !== expected) {
      return ['malformed_message', `a legacy body report does not leave its gate ${expected}`];
    }
  }
  return null;
}

// Returns why the gate of a successful `job_proceed` reply contradicts the
// page `request` delivered, or null. The final page authorizes execution;
// any other page leaves the gate waiting under the request's token with the
// page's UTF-8 bytes received after its offset, as the worker counts them,
// and with the declaration the page carried, if any.
function proceededGateProblem(gate, request) {
  if (request.proceed === true) {
    return gate?.state === 'authorized' ? null : 'a proceeded job is not reported as authorized at its gate';
  }
  const data = request.data ?? '';
  if (gate?.state !== 'waiting' || gate.token !== request.token || typeof data !== 'string'
    || gate.received !== request.offset + Buffer.byteLength(data, 'utf8')) {
    return 'a delivered page does not leave the gate waiting with its bytes received';
  }
  const declared = request.specification;
  if (declared !== undefined
    && (gate.bytes !== (declared?.bytes ?? 0) || gate.paths !== (declared?.paths ?? 0))) {
    return 'a declaring page does not leave the gate waiting with its declaration';
  }
  return null;
}

// Returns why the `gate` of a job reply in `state` is outside the reply
// contract, or null. A queued job reports no gate; only a running job waits.
function jobGateProblem(gate, state) {
  if (!isPlainObject(gate) || state === 'queued') return 'gate is not the gate of a selected job';
  if (gate.state === 'authorized' || gate.state === 'closed') return null;
  if (!['waiting', 'registration', 'attempted', 'executing', 'reported'].includes(gate.state)) {
    return `gate state ${JSON.stringify(gate.state)} is not a gate state`;
  }
  if (state !== 'running') return `a ${state} job is reported as waiting at its gate`;
  if (gate.state === 'attempted' || gate.state === 'reported') return null;
  if (gate.state === 'executing') {
    return typeof gate.token === 'string' && GATE_TOKEN.test(gate.token) ? null : 'an executing gate has no token';
  }
  if (gate.state === 'registration') {
    const { token, operation_id: operationId, generation, round, permit_token: permitToken } = gate;
    if (typeof token !== 'string' || !GATE_TOKEN.test(token)
      || ![operationId, generation, permitToken].every((value) => typeof value === 'string' && DIGEST.test(value))
      || !Number.isSafeInteger(round) || round < 1 || round > 0xffffffff) {
      return 'a registration wait has no token, or no operation, generation, round and permit';
    }
    return null;
  }
  if (typeof gate.token !== 'string' || !GATE_TOKEN.test(gate.token) || !isCount(gate.received)) {
    return 'a waiting gate has no token or no received count';
  }
  // Nothing is received before the declaration.
  if (gate.bytes === undefined && gate.paths === undefined) {
    return gate.received === 0 ? null : 'an undeclared gate reports received bytes';
  }
  if (![gate.bytes, gate.paths].every(isCount) || gate.received > gate.bytes) {
    return 'a waiting gate has no declared bytes and paths, or received more than it declared';
  }
  return null;
}

// Returns why an `engine` reply does not match the worker's reply contract
// for request type `requestType`, as [code, reason], or null.
function engineReplyProblem(message, requestType) {
  const { admission, queued, running, stopping, retained, settled, codec_active: codecActive } = message;
  if (!ADMISSION_STATES.has(admission)) {
    return ['malformed_message', `admission ${JSON.stringify(admission)} is not an admission state`];
  }
  if (![queued, running, stopping, retained].every(isCount) || stopping > running) {
    return ['malformed_message', 'queued, running, stopping and retained are not consistent counts'];
  }
  // Codec grants are held only by running jobs.
  if (codecActive !== undefined && (!isCount(codecActive) || codecActive > running)) {
    return ['malformed_message', 'codec_active is not a count within running'];
  }
  if (settled !== (queued === 0 && running === 0)) {
    return ['malformed_message', 'settled does not match the queued and running counts'];
  }
  if (requestType === 'engine_drain' && admission === 'open') {
    return ['malformed_message', 'admission is still open after a drain'];
  }
  if (requestType === 'engine_shutdown' && (admission !== 'stopping' || queued !== 0)) {
    return ['malformed_message', 'the engine is not stopping with an empty queue after a shutdown'];
  }
  return null;
}

// Returns why a records-only recovery reply does not match its contract for
// `request`, as [code, reason], or null. Only the shape the client relies on
// is checked; the worker alone decides what the records hold.
function recoveryReplyProblem(message, request) {
  const isNext = (value) => value === null || isCount(value);
  if (message.type === 'recovery_view') {
    const { page } = message;
    if (!isPlainObject(page) || typeof page.processing_restricted !== 'boolean'
      || !Array.isArray(page.entries) || !(page.next === null || isPlainObject(page.next))) {
      return ['malformed_message', 'page is not a projection page'];
    }
    return null;
  }
  if (message.type === 'recovery_obligations') {
    const { digest, total, offset, obligations, next } = message;
    if (typeof digest !== 'string' || !DIGEST.test(digest) || !isCount(total) || offset !== (request.offset ?? 0)
      || !Array.isArray(obligations) || !isNext(next)
      || (next === null ? offset + obligations.length !== total : next !== offset + obligations.length)) {
      return ['malformed_message', 'obligations page is not consistent'];
    }
    if (message.operation_id !== request.operation_id || message.decision !== request.decision) {
      return ['correlation_mismatch', 'obligations page names another operation or decision'];
    }
    return null;
  }
  const { job_id: jobId, request: retained, offset, items, accepted, next } = message;
  if (jobId !== request.job_id) return ['correlation_mismatch', `job_id ${jobId} does not match the requested job`];
  if (!isPlainObject(retained) || !isCount(retained.items) || !isCount(retained.accepted)
    || offset !== (request.offset ?? 0) || !Array.isArray(items) || !Array.isArray(accepted) || !isNext(next)
    || (next === null ? offset + items.length + accepted.length !== retained.items + retained.accepted
      : next !== offset + items.length + accepted.length)) {
    return ['malformed_message', 'reconciliation request page is not consistent'];
  }
  return null;
}

// Validates the reply to `request`, a job request built by jobRequestMessage,
// and returns the reply's fields without `type` and `id`. A worker error frame
// carrying the request's id is thrown as WorkerErrorResponse; any other error
// frame is a correlation failure, never a rejection of this request. These
// checks only refuse replies outside the worker's reply contract: the worker
// alone decides job state.
export function readJobReply(message, request) {
  if (!isPlainObject(request)) {
    throw new WorkerProtocolError('malformed_message', 'the job request must be an object');
  }
  const { id: expectedId, type: requestType } = request;
  assertRequestId(expectedId, 'the expected request id');
  const replyType = JOB_REQUESTS.get(requestType);
  if (replyType === undefined) {
    throw new WorkerProtocolError('malformed_message', `"${requestType}" is not a job request type`);
  }
  throwIfWorkerError(message, expectedId, { correlated: true });
  if (message.type !== replyType) {
    throw new WorkerProtocolError('unsupported_message', `expected "${replyType}", received "${message.type}"`);
  }
  if (!isRequestId(message.id)) {
    throw new WorkerProtocolError('malformed_message', `${replyType} id ${JSON.stringify(message.id)} is not a valid request id`);
  }
  if (message.id !== expectedId) {
    throw new WorkerProtocolError('correlation_mismatch', `reply id ${message.id} does not match request id ${expectedId}`);
  }
  let problem;
  if (replyType === 'job') problem = jobReplyProblem(message, request);
  else if (replyType === 'engine') problem = engineReplyProblem(message, requestType);
  else problem = recoveryReplyProblem(message, request);
  if (problem) {
    const [code, reason] = problem;
    throw new WorkerProtocolError(code, `worker sent an invalid "${replyType}" reply: ${reason}`);
  }
  const { type, id, ...fields } = message;
  return Object.freeze(fields);
}
