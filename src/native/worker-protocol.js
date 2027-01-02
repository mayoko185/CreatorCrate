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
//
// Protocol 3 answers every exchange promptly. A records-only request that
// reads the database or the managed Backups (`recovery_view`,
// `recovery_obligations`, `backup_list`, `backup_inspect`) is accepted
// with a `read` reply (`read_id`, `state: 'pending'`); `read_query` then
// reports the read `pending`, `completed` with its `result` (the reply the
// request names) or `failed` with its `error` (`{ code, message }`), and
// `read_release` ends it (`released`). Acceptance is not completion. A job
// whose continuation waits for the worker's database write owner reports
// `write`: `accepted`, or `deferred` with its failure class `reason` and
// whether an attempt's commit was `uncertain`.
//
// Correlated sessions (D3-DEC11 to DEC14). A client that asks for the
// `correlated` capability gets bounded exchanges answered by id as each
// completes, out of order: 8 ordinary, 8 protected bulk, 8 protected control
// and 1 retirement exchange, named in the `hello` reply with the session's
// identity. Exchange ids must increase strictly in the order the worker reads
// them, so a request is encoded without its id (`encodeRequestBody`) and the
// id is bound when its frame is written (`requestFrame`). A request presenting
// the owner token of what it names is protected; a bare job or read number
// grants nothing. Full-width identities, counts and positions are canonical
// decimal strings and stay strings here. A frame is routed by its envelope
// (`scanEnvelope`) before it is decoded, so a result page is never parsed
// whole (src/native/result-consumer.js).
//
// Authentication. A correlated job session that also asks for the
// `authentication` capability carries typed requests to the worker's
// authentication owner (src/native/authentication-client.js): `auth_begin`
// declares a request and the exact form of its inputs, `auth_input` carries
// the next page of one input as the Base64 of its UTF-16LE code units, and
// `auth_query`, `auth_release` and `auth_resolve` report, end and settle it.
// Each is answered `auth` with its `auth_id` and `state`; presenting the
// owner token the acceptance named makes query, release and resolution
// protected control.

export const WORKER_PROTOCOL = Object.freeze({
  // Must equal PROTOCOL_VERSION in protocol.rs; only the exact version is spoken.
  version: 3,
  headerBytes: 4,
  // Must equal MAX_MESSAGE_BYTES in protocol.rs; applies in both directions.
  maxMessageBytes: 64 * 1024,
  workerName: 'creatorcrate-native-worker',
});

export const JOB_CAPABILITY = 'jobs';
export const RECOVERY_CAPABILITY = 'recovery';
export const CORRELATED_CAPABILITY = 'correlated';
// Must equal AUTHENTICATION_CAPABILITY in protocol.rs.
export const AUTHENTICATION_CAPABILITY = 'authentication';
// protocol/authentication.rs REQUESTS, and the requests of them that are
// protected control for the owner of the request they name (CONTROL).
export const AUTHENTICATION_REQUESTS = Object.freeze(['auth_begin', 'auth_input', 'auth_query', 'auth_release', 'auth_resolve']);
export const AUTHENTICATION_CONTROL = Object.freeze(new Set(['auth_query', 'auth_release', 'auth_resolve']));
// Must equal transport::{ORDINARY, BULK, CONTROL, RETIREMENT} in the worker,
// which names them in a correlated `hello` reply.
export const EXCHANGES = Object.freeze({ ordinary: 8, bulk: 8, control: 8, retirement: 1 });
// Protected classes of a request presenting the owner of what it names
// (protocol.rs CONTROL_REQUESTS and BULK_REQUESTS).
export const CONTROL_REQUESTS = Object.freeze(new Set([
  'job_proceed', 'notification_proceed', 'scan_proceed', 'job_cancel', 'job_abandon', 'job_registration',
  'result_release', 'result_publish_report',
]));
export const BULK_REQUESTS = Object.freeze(new Set([
  'job_query', 'job_status', 'job_release', 'result_read', 'recovery_result', 'read_query', 'read_page',
  'read_release',
]));
// The largest canonical decimal identity (u64::MAX).
export const MAX_DECIMAL = '18446744073709551615';
// The requests that act on a creation owner's operations (protocol.rs,
// crate::issuance::REQUESTS and crate::creations::CLOSE): each admits one
// `creation_ticket` or `creation_close` job under the request's own authority,
// from the same submission sequence as `job_submit`, and issues its delivery
// owner.
export const ISSUANCE_REQUESTS = Object.freeze(new Set([
  'creation_issue', 'creation_prepare', 'creation_recover', 'creation_resume', 'creation_close',
]));
// What an owner reads of its creations that the worker completes
// (crate::creations::READS).
export const CREATION_READS = Object.freeze(new Set(['creation_status', 'creation_list']));
// A posting helper's change of its own Social Preparation session
// (crate::helper): admitted like an issuance, under the capability it presents.
export const HELPER_CHANGE = 'helper_change';
// The catalogue reads (protocol.rs, crate::catalogue::REQUESTS) and a posting
// helper's of its own session (crate::helper), served in a correlated session.
export const CATALOGUE_REQUESTS = Object.freeze(new Set([
  'catalogue_projects', 'catalogue_assets', 'catalogue_library', 'catalogue_release', 'catalogue_picker',
  'catalogue_tags', 'catalogue_options', 'catalogue_settings', 'catalogue_processing',
  'catalogue_books', 'catalogue_notes', 'catalogue_book_export', 'catalogue_releases', 'helper_read',
]));
// The application's own notification work (crate::notifications): a read, the
// admission of an operation and the delivery of its specification. They act for
// no web request, and none carries an authority.
export const NOTIFICATION_READ = 'notification_read';
export const NOTIFICATION_SUBMIT = 'notification_submit';
export const NOTIFICATION_PROCEED = 'notification_proceed';
// What the application observes about itself (crate::observations): each admits
// one job of its own. Whether the database answers (crate::health): a read
// that takes nothing. Neither acts for a web request or carries an authority.
export const OBSERVATION_APPEND = 'observation_append';
export const OBSERVATION_PRUNE = 'observation_prune';
export const OBSERVATIONS = Object.freeze(new Set([OBSERVATION_APPEND, OBSERVATION_PRUNE]));
export const HEALTH_READ = 'health_read';
// The index of generated images (crate::publications): a read, and a change
// that admits one job of its own. They act for no web request, and neither
// carries an authority.
export const PUBLICATION_READ = 'publication_read';
export const PUBLICATION_CHANGE = 'publication_change';
// The application's own project scans (crate::scan::scheduled): the read of
// the projects scanned, the admission of a scan or of the scans' timing, and
// the opening of its gate. They act for no web request, and none carries an
// authority.
export const SCAN_READ = 'scan_read';
export const SCAN_SUBMIT = 'scan_submit';
export const SCAN_PROCEED = 'scan_proceed';
// The requests whose acceptance admits a job and issues its delivery owner.
export const ADMISSIONS = Object.freeze(new Set([
  'job_submit', ...ISSUANCE_REQUESTS, HELPER_CHANGE, NOTIFICATION_SUBMIT, ...OBSERVATIONS, PUBLICATION_CHANGE, SCAN_SUBMIT,
]));
// Request type -> reply type.
const JOB_REQUESTS = new Map([
  ...[...ADMISSIONS].map((type) => [type, 'job']),
  ['job_query', 'job'],
  ['job_cancel', 'job'],
  ['job_abandon', 'job'],
  ['job_release', 'job'],
  ['job_proceed', 'job'],
  [NOTIFICATION_PROCEED, 'job'],
  [SCAN_PROCEED, 'job'],
  ['job_registration', 'job'],
  ['engine_query', 'engine'],
  ['engine_drain', 'engine'],
  ['engine_shutdown', 'engine'],
  ['recovery_view', 'read'],
  ['recovery_obligations', 'read'],
  ['backup_list', 'read'],
  ['backup_inspect', 'read'],
  ['recovery_result', 'recovery_result'],
  ...[...CATALOGUE_REQUESTS, ...CREATION_READS, NOTIFICATION_READ, HEALTH_READ, PUBLICATION_READ, SCAN_READ].map((type) => [type, 'read']),
  ['read_query', 'read'],
  ['read_page', 'read_page'],
  ['read_release', 'read'],
  ['job_status', 'job_status'],
  ['result_read', 'result_page'],
  ['result_release', 'result_released'],
  ['result_publish_report', 'report_published'],
  ['report_read', 'report_page'],
  ['report_release', 'report_released'],
  ...AUTHENTICATION_REQUESTS.map((type) => [type, 'auth']),
]);
// The requests that need the recovery capability.
export const RECOVERY_REQUESTS = Object.freeze([
  'recovery_view', 'recovery_obligations', 'recovery_result', 'read_query', 'read_page', 'read_release',
  'backup_list', 'backup_inspect', ...CATALOGUE_REQUESTS, ...CREATION_READS, NOTIFICATION_READ, HEALTH_READ,
  PUBLICATION_READ, SCAN_READ,
]);
// The records-only requests answered by a read, and the reply type its result has.
export const READ_REQUESTS = Object.freeze(new Map([
  ['recovery_view', 'recovery_view'],
  ['recovery_obligations', 'recovery_obligations'],
  // The managed Backup listing and inspection (DBF-L4-WP3), served where the
  // worker's composition manages Backups.
  ['backup_list', 'backup_list'],
  ['backup_inspect', 'backup_inspect'],
  ...[...CREATION_READS].map((type) => [type, type]),
  // Retained in pages (`readPagedResult`), but for the one that answers a flag
  // and the one that is of a project's storage (`isOwnershipRead`).
  ...[...CATALOGUE_REQUESTS].map((type) => [type, 'asset_presence']),
  [NOTIFICATION_READ, 'notification_read'],
  [HEALTH_READ, 'health'],
  [PUBLICATION_READ, 'publication_read'],
  [SCAN_READ, 'scan_read'],
]));
// The most bytes of one retained result (reads/snapshot.rs CEILING_BYTES),
// and the version of its records' format.
export const SNAPSHOT_BYTES = 32 * 1024 * 1024;
const SNAPSHOT_FORMAT = 1;
// What the worker knows of one Backup's validity, and those of them that
// report a completed check.
const VERIFICATION_STATUSES = Object.freeze(['verified', 'failed', 'unverified', 'unavailable', 'verifying']);
const CHECKED_STATUSES = new Set(['verified', 'failed']);
const VERIFY_OUTCOMES = new Set([...CHECKED_STATUSES, 'unavailable', 'not_found', 'refused', 'stopped']);

// A status with the time of its check, which exactly a completed one has.
function isVerification(verification) {
  return isPlainObject(verification) && VERIFICATION_STATUSES.includes(verification.status)
    && (CHECKED_STATUSES.has(verification.status) ? typeof verification.completed_at === 'string' : verification.completed_at === null);
}

const isMessageList = (errors) => Array.isArray(errors) && errors.every((error) => typeof error === 'string');

/**
 * Whether `summary` is the outcome of an explicit verification of the Backup
 * `filename` (`database_backup`, operation `verify`): a completed check has
 * its time, only a failed one its reasons, and only a refusal its cause.
 */
export function isVerifyOutcome(summary, filename) {
  if (!isPlainObject(summary) || summary.operation !== 'verify' || !VERIFY_OUTCOMES.has(summary.outcome)) return false;
  const refused = summary.outcome === 'refused';
  return (summary.filename === filename || (summary.filename === null && refused))
    && isMessageList(summary.errors) && (summary.errors.length > 0) === (summary.outcome === 'failed')
    && (CHECKED_STATUSES.has(summary.outcome) ? typeof summary.completed_at === 'string' : summary.completed_at === null)
    && (refused ? typeof summary.refusal === 'string' : summary.refusal === null);
}

// What the former processing writers left that recovery has not taken over.
const isUnadoptedLegacy = (left) => isPlainObject(left) && isCount(left.groups) && isCount(left.files) && typeof left.gated === 'boolean';

// One managed Backup's listing metadata, as a page or an inspection carries it.
function isBackupEntry(entry) {
  return isPlainObject(entry) && typeof entry.filename === 'string' && entry.filename !== ''
    && typeof entry.created_at === 'string' && Number.isSafeInteger(entry.modified_ms) && isCount(entry.size_bytes);
}
const READ_STATES = new Set(['pending', 'completed', 'failed', 'released']);
const WRITE_STATES = new Set(['accepted', 'deferred']);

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
  ['id', new Set([
    'ping', 'pong', 'error', 'job', 'engine', 'read', 'read_page', 'recovery_result', 'job_status', 'result_released',
    'report_published', 'report_page', 'report_released', 'auth', 'scan_skipped',
  ])],
  ['job_id', new Set([
    'job', 'recovery_result', 'job_status', 'result_released', 'report_published', 'report_page', 'report_released',
  ])],
  ['read_id', new Set(['read', 'read_page'])],
  ['auth_id', new Set(['auth'])],
]);
const CANONICAL_DECIMAL = /^(?:0|[1-9][0-9]{0,19})$/;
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

/** The job kind of a project scan (crate::scan::KIND), and the key of every scan's result. */
export const PROJECT_SCAN = 'project_scan';
/** The job kind of a scan of the application's own (crate::scan::scheduled::KIND). */
export const SCHEDULED_SCAN = 'scheduled_scan';
/** The job kind that records the timing of those, and the key of its result. */
export const SCAN_SCHEDULE = 'scan_schedule';
/** The database is not the one a request of those was about. */
export const GENERATION_CHANGED = 'generation_changed';
// The reply that makes no scan because the project has one, and what it says.
const SCAN_SKIPPED = 'scan_skipped';
const SKIPPED_ACTIVE = 'skipped_active';
// What the grant of a project's scans begins with (crate::jobs::SCAN_LANE).
const SCAN_LANE = 'project-scan:';
// Why a project scan reconciled nothing (crate::scan, crate::scan::root and
// crate::persistence::scan).
const SCAN_FAILURES = new Set([
  'PROJECT_NOT_FOUND', 'ARCHIVED_SCAN', 'UNBOUND', 'PROJECT_DIRECTORY_INVALID', 'PROJECT_DIRECTORY_MISSING',
  'PROJECT_DIRECTORY_UNREADABLE', 'MARKER_MISSING', 'MARKER_UNSAFE', 'MARKER_UNREADABLE', 'MARKER_MALFORMED',
  'MARKER_MISMATCH', 'IDENTITY_CHANGED', 'RECONCILIATION_REFUSED', 'SCAN_UNREADABLE', 'SCAN_CAPACITY_EXCEEDED',
  'SCAN_DATABASE_FAILED', 'SCAN_OUTCOME_UNKNOWN', GENERATION_CHANGED,
]);
const SCAN_COUNTS = ['added', 'updated', 'removed', 'held', 'unconfirmed', 'total'];
// One code per requested path (`Coverage::from_code`).
const SCAN_COVERAGE = /^[rmehi]*$/;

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

/** A canonical decimal identity within u64: digits, no sign, no leading zero, at most u64::MAX. */
export function isCanonicalDecimal(value) {
  return typeof value === 'string' && CANONICAL_DECIMAL.test(value)
    && (value.length < MAX_DECIMAL.length || value <= MAX_DECIMAL);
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

// What binding an exchange id adds to a body: `,"id":`, at most 16 digits
// (2^53 - 1) and the closing brace.
const ID_SUFFIX_BYTES = 6 + 16 + 1;

/**
 * Encodes request `type` with `fields` as a frame body without its exchange
 * id: the JSON object up to, not including, its closing brace. The id is
 * bound when the frame is written (`requestFrame`), because a correlated
 * session requires exchange ids to increase in the order it reads them,
 * whatever order requests were queued in. Refuses, before anything is sent,
 * a body that could not fit one frame with any id.
 */
export function encodeRequestBody(type, fields = {}) {
  if (!JOB_REQUESTS.has(type) && type !== 'ping') {
    throw new WorkerProtocolError('malformed_message', `"${type}" is not a request type`);
  }
  if (!isPlainObject(fields) || Object.hasOwn(fields, 'type') || Object.hasOwn(fields, 'id')) {
    throw new WorkerProtocolError('malformed_message', 'request fields must be an object without "type" or "id"');
  }
  const text = JSON.stringify({ ...fields, type });
  const body = Buffer.from(text.slice(0, -1), 'utf8');
  if (body.length + ID_SUFFIX_BYTES > maxMessageBytes) {
    throw new WorkerProtocolError(
      'message_too_large',
      `request of ${body.length + ID_SUFFIX_BYTES} bytes exceeds the ${maxMessageBytes}-byte limit`,
    );
  }
  return body;
}

/** The complete frame of `body` (from encodeRequestBody) bound to exchange `id`. */
export function requestFrame(body, id) {
  assertRequestId(id, 'an exchange id');
  const suffix = `,"id":${id}}`;
  const length = body.length + suffix.length;
  const frame = Buffer.allocUnsafe(headerBytes + length);
  frame.writeUInt32BE(length, 0);
  body.copy(frame, headerBytes);
  frame.write(suffix, headerBytes + body.length, 'latin1');
  return frame;
}

/**
 * What validating a reply to request `type` with `fields` and exchange `id`
 * needs, without the request's bulk: a page's data is kept as its UTF-8
 * byte count and a submission's job is dropped, so an answer can be checked
 * after the request was encoded and written.
 */
export function requestExpectation(type, id, fields = {}) {
  // An authentication request's inputs and pages are never kept.
  const { data, job, inputs, ...rest } = fields;
  const expectation = { ...rest, type, id };
  if (type === 'job_proceed' || type === NOTIFICATION_PROCEED || type === SCAN_PROCEED) expectation.dataBytes = typeof data === 'string' ? Buffer.byteLength(data, 'utf8') : 0;
  return expectation;
}

/**
 * Decodes one complete frame payload into its message: UTF-8, then JSON,
 * with every identifier written as a non-negative integer. Throws
 * WorkerProtocolError; the caller decides whether that ends its stream.
 */
export function decodeMessage(payload) {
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
    throw new WorkerProtocolError('malformed_message', `frame is not valid UTF-8 JSON: ${err.message}`);
  }
  if (!isPlainObject(message) || typeof message.type !== 'string') {
    throw new WorkerProtocolError('malformed_message', 'frame is not an object with a string "type"');
  }
  for (const [field, source] of sources.get(message) ?? []) {
    if (IDENTIFIER_FIELDS.get(field).has(message.type) && !INTEGER_SOURCE.test(source)) {
      throw new WorkerProtocolError('malformed_message', `frame ${field} ${source} is not written as a non-negative integer`);
    }
  }
  return message;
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
    try {
      return decodeMessage(payload);
    } catch (err) {
      return this.#fail(err.code, err.message);
    }
  }
}

/**
 * Incremental reader of a frame stream that yields one complete frame
 * payload at a time and decodes nothing. `feed(chunk)` takes the next chunk
 * once the previous one is exhausted; `next()` returns the next complete
 * payload, an owned buffer of exactly its declared length, or null once the
 * chunk is exhausted. Between calls it holds at most the current chunk, one
 * header and one payload of at most the frame limit, checked from the
 * header before any payload byte is copied. Any error leaves it failed.
 */
export class FrameReader {
  #header = Buffer.alloc(headerBytes);
  #headerFilled = 0;
  #payload = null;
  #payloadFilled = 0;
  #chunk = null;
  #offset = 0;
  #failure = null;

  feed(chunk) {
    if (this.#failure) throw this.#failure;
    if (this.#chunk !== null) throw new Error('the previous chunk was not read to its end');
    this.#chunk = chunk;
    this.#offset = 0;
  }

  next() {
    if (this.#failure) throw this.#failure;
    const chunk = this.#chunk;
    if (chunk === null) return null;
    while (this.#offset < chunk.length) {
      if (this.#payload === null) {
        const copied = copyInto(this.#header, this.#headerFilled, chunk, this.#offset);
        this.#headerFilled += copied;
        this.#offset += copied;
        if (this.#headerFilled < headerBytes) break;
        const length = this.#header.readUInt32BE(0);
        if (length > maxMessageBytes) {
          this.#failure = new WorkerProtocolError('message_too_large', `frame of ${length} bytes exceeds the ${maxMessageBytes}-byte limit`);
          this.#chunk = null;
          throw this.#failure;
        }
        this.#payload = Buffer.alloc(length);
        this.#payloadFilled = 0;
      }
      const copied = copyInto(this.#payload, this.#payloadFilled, chunk, this.#offset);
      this.#payloadFilled += copied;
      this.#offset += copied;
      if (this.#payloadFilled < this.#payload.length) break;
      const payload = this.#payload;
      this.#headerFilled = 0;
      this.#payload = null;
      this.#payloadFilled = 0;
      if (this.#offset >= chunk.length) this.#chunk = null;
      return payload;
    }
    this.#chunk = null;
    return null;
  }

  /** Bytes of an incomplete frame held. */
  get buffered() {
    return this.#headerFilled + this.#payloadFilled;
  }

  // Call when the stream ends. Throws if it ended inside a frame.
  end() {
    if (this.#failure) throw this.#failure;
    if (this.buffered > 0) {
      this.#failure = new WorkerProtocolError('truncated_message', `stream ended with ${this.buffered} bytes of an incomplete frame`);
      throw this.#failure;
    }
  }
}

// JSON scanning of a frame's top level, byte by byte, without decoding it.
const QUOTE = 0x22;
const BACKSLASH = 0x5c;
const isSpace = (byte) => byte === 0x20 || byte === 0x09 || byte === 0x0a || byte === 0x0d;

function scanFailure(reason) {
  return new WorkerProtocolError('malformed_message', `frame envelope ${reason}`);
}

// The index after the JSON string that starts at `at`.
function skipString(payload, at) {
  let i = at + 1;
  while (i < payload.length) {
    const byte = payload[i];
    if (byte === BACKSLASH) i += 2;
    else if (byte === QUOTE) return i + 1;
    else i += 1;
  }
  throw scanFailure('holds an unterminated string');
}

// The index after the JSON value that starts at `at`.
function skipValue(payload, at) {
  const first = payload[at];
  if (first === QUOTE) return skipString(payload, at);
  if (first === 0x7b || first === 0x5b) {
    let depth = 0;
    let i = at;
    while (i < payload.length) {
      const byte = payload[i];
      if (byte === QUOTE) {
        i = skipString(payload, i);
        continue;
      }
      if (byte === 0x7b || byte === 0x5b) depth += 1;
      else if (byte === 0x7d || byte === 0x5d) {
        depth -= 1;
        if (depth === 0) return i + 1;
      }
      i += 1;
    }
    throw scanFailure('holds an unterminated object or array');
  }
  let i = at;
  while (i < payload.length && payload[i] !== 0x2c && payload[i] !== 0x7d && !isSpace(payload[i])) i += 1;
  if (i === at) throw scanFailure('holds an empty value');
  return i;
}

/**
 * The routing facts of one frame payload, read from its top-level members
 * without decoding the rest: its `type`, and the source text of its `id` and
 * `exchange` (a number's digits, `null`, or undefined when absent). Nested
 * content is only skipped, so a result page is never parsed here. Throws
 * WorkerProtocolError for a payload that is not a JSON object, or that names
 * a routing member twice. Full validation happens where the frame is
 * consumed.
 */
export function scanEnvelope(payload) {
  let i = 0;
  const skipSpace = () => { while (i < payload.length && isSpace(payload[i])) i += 1; };
  skipSpace();
  if (payload[i] !== 0x7b) throw scanFailure('is not a JSON object');
  i += 1;
  let type;
  let id;
  let exchange;
  skipSpace();
  if (payload[i] === 0x7d) throw scanFailure('is an empty object');
  for (;;) {
    skipSpace();
    if (payload[i] !== QUOTE) throw scanFailure('has a member without a string name');
    const nameEnd = skipString(payload, i);
    const name = payload.subarray(i + 1, nameEnd - 1);
    i = nameEnd;
    skipSpace();
    if (payload[i] !== 0x3a) throw scanFailure('has a member without a value');
    i += 1;
    skipSpace();
    const valueEnd = skipValue(payload, i);
    const routing = name.length <= 8 ? name.toString('latin1') : '';
    if (routing === 'type' || routing === 'id' || routing === 'exchange') {
      const source = payload.toString('utf8', i, valueEnd);
      const seen = routing === 'type' ? type : routing === 'id' ? id : exchange;
      if (seen !== undefined) throw scanFailure(`names "${routing}" twice`);
      if (routing === 'type') {
        if (payload[i] !== QUOTE) throw scanFailure('has a "type" that is not a string');
        try {
          type = JSON.parse(source);
        } catch {
          throw scanFailure('has a malformed "type"');
        }
      } else if (routing === 'id') id = source;
      else exchange = source;
    }
    i = valueEnd;
    skipSpace();
    if (payload[i] === 0x2c) {
      i += 1;
      continue;
    }
    if (payload[i] === 0x7d) break;
    throw scanFailure('is not a well-formed object');
  }
  i += 1;
  skipSpace();
  if (i !== payload.length) throw scanFailure('continues after its object');
  if (typeof type !== 'string') throw scanFailure('has no string "type"');
  return { type, id, exchange };
}

/**
 * The exchange id `source` (from scanEnvelope) names: a request id, null for
 * `null` or an absent member, and undefined for anything else.
 */
export function routedId(source) {
  if (source === undefined || source === 'null') return null;
  if (!INTEGER_SOURCE.test(source)) return undefined;
  const value = Number(source);
  return isRequestId(value) ? value : undefined;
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
  if (!granted.includes(CORRELATED_CAPABILITY)) {
    return Object.freeze({ ...identity, capabilities: Object.freeze([...granted]) });
  }
  // The exchange limits are the transport's; a worker naming others would be
  // refused requests this side believes it may send, or end the session.
  const { exchanges, session } = message;
  if (!isPlainObject(exchanges) || Object.keys(exchanges).length !== Object.keys(EXCHANGES).length
    || Object.entries(EXCHANGES).some(([name, limit]) => exchanges[name] !== limit)) {
    throw new WorkerProtocolError('incompatible_protocol', 'worker "hello" names exchange limits other than the transport\'s');
  }
  const jobsGranted = granted.includes(JOB_CAPABILITY);
  if (jobsGranted ? !isCanonicalDecimal(session) : session !== undefined) {
    throw new WorkerProtocolError('malformed_message', 'worker "hello" has no canonical session identity for its jobs');
  }
  return Object.freeze({
    ...identity,
    capabilities: Object.freeze([...granted]),
    exchanges: EXCHANGES,
    ...(jobsGranted ? { session } : {}),
  });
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
  // defines its own summary; a recovery outcome names its `status`. A job that
  // bears an owned result never reports one here.
  if (message.result !== undefined
    && (!isPlainObject(message.result) || state === 'queued' || state === 'running'
      || (kind === 'recovery' && typeof message.result.status !== 'string'))) {
    return ['malformed_message', "result must be a terminal job's object, with a string status for recovery"];
  }
  const gateProblem = message.gate === undefined ? null : jobGateProblem(message.gate, state);
  if (gateProblem) return ['malformed_message', gateProblem];
  // Engine state of a running continuation's pending database write.
  if (message.write !== undefined) {
    const { write } = message;
    if (state !== 'running' || !isPlainObject(write) || !WRITE_STATES.has(write.state)
      || (write.state === 'deferred'
        ? typeof write.reason !== 'string' || write.reason === '' || typeof write.uncertain !== 'boolean'
        : write.reason !== undefined || write.uncertain !== undefined)) {
      return ['malformed_message', "write must be a running job's accepted or deferred write"];
    }
  }
  // The delivery owner an admission issues, or a release passes on to the
  // result it bears, in a correlated session; nothing else carries one.
  if (message.owner !== undefined
    && (!isCanonicalDecimal(message.owner) || !(ADMISSIONS.has(request.type) || request.type === 'job_release'))) {
    return ['malformed_message', 'owner is not a canonical owner token of an admission or a release'];
  }
  if (ADMISSIONS.has(request.type) && state !== 'queued') {
    return ['malformed_message', `a newly admitted job is reported as ${state}`];
  }
  if (!ADMISSIONS.has(request.type) && jobId !== request.job_id) {
    return ['correlation_mismatch', `job_id ${jobId} does not match the requested job ${JSON.stringify(request.job_id)}`];
  }
  if (request.type === 'job_proceed' || request.type === NOTIFICATION_PROCEED || request.type === SCAN_PROCEED) {
    const proceedProblem = proceededGateProblem(message.gate, request);
    if (proceedProblem) return ['malformed_message', proceedProblem];
  }
  // The report is taken under the worker's lock before the job can act on it.
  if (request.type === 'job_registration' && message.gate?.state !== 'attempted') {
    return ['malformed_message', 'a reported registration is not reported as attempted at its gate'];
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
  // An expectation (requestExpectation) keeps the page's byte count only.
  const data = request.data ?? '';
  const bytes = request.dataBytes ?? (typeof data === 'string' ? Buffer.byteLength(data, 'utf8') : NaN);
  if (gate?.state !== 'waiting' || gate.token !== request.token || gate.received !== request.offset + bytes) {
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
  if (!['waiting', 'registration', 'attempted'].includes(gate.state)) {
    return `gate state ${JSON.stringify(gate.state)} is not a gate state`;
  }
  if (state !== 'running') return `a ${state} job is reported as waiting at its gate`;
  if (gate.state === 'attempted') return null;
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

const RESULT_STATES = new Set(['pending', 'available', 'released']);
const RELEASED_HOW = new Set(['acknowledged', 'surrendered']);

function resultIdentityProblem(result) {
  return isPlainObject(result) && isCanonicalDecimal(result.session) && isCanonicalDecimal(result.job)
    ? null : 'result is not an identity of canonical session and job decimals';
}

// Returns why a compact `job_status` reply does not match its contract for
// `request`, as [code, reason], or null: one coherent observation, its
// counters canonical decimals, and `result` null for a job bearing no owned
// result, else its exact identity and disposition.
function statusReplyProblem(message, request) {
  const { job_id: jobId, kind, project, state, stop_requested: stopRequested, progress, failure, result } = message;
  if (!isJobId(jobId)) return ['malformed_message', 'job_id is not an integer from 1 to 2^53-1'];
  if (jobId !== request.job_id) {
    return ['correlation_mismatch', `job_id ${jobId} does not match the requested job ${JSON.stringify(request.job_id)}`];
  }
  if (typeof kind !== 'string' || kind === '' || typeof project !== 'string' || project === '') {
    return ['malformed_message', 'kind and project are not non-empty strings'];
  }
  if (!JOB_STATES.has(state) || typeof stopRequested !== 'boolean' || (stopRequested && state !== 'running')) {
    return ['malformed_message', 'state and stop_requested are not a consistent job state'];
  }
  if (!isPlainObject(progress) || !isCanonicalDecimal(progress.completed) || !isCanonicalDecimal(progress.total)
    || BigInt(progress.completed) > BigInt(progress.total)) {
    return ['malformed_message', 'progress is not canonical decimals with completed within total'];
  }
  if (state === 'failed' ? typeof failure !== 'string' : failure !== undefined) {
    return ['malformed_message', 'failure must be a string exactly when the job failed'];
  }
  const gateProblem = message.gate === undefined ? null : jobGateProblem(message.gate, state);
  if (gateProblem) return ['malformed_message', gateProblem];
  if (result === null) return null;
  const identity = resultIdentityProblem(result);
  if (identity) return ['malformed_message', identity];
  if (result.job !== String(jobId)) return ['correlation_mismatch', 'the result identity names another job'];
  if (!RESULT_STATES.has(result.state)
    || (result.state === 'released' ? !RELEASED_HOW.has(result.how) : result.how !== undefined)) {
    return ['malformed_message', 'the result state is not pending, available or released with how'];
  }
  if (result.state !== 'pending' && (state === 'queued' || state === 'running')) {
    return ['malformed_message', 'a result of a job still under way is reported sealed'];
  }
  return null;
}

// Returns why a `result_released` reply does not match its contract for
// `request`, as [code, reason], or null: the exact identity released and
// the disposition recorded, `repeated` when an earlier release recorded it.
function releasedReplyProblem(message, request) {
  if (message.job_id !== request.job_id) return ['correlation_mismatch', 'job_id does not match the requested job'];
  const identity = resultIdentityProblem(message.result);
  if (identity) return ['malformed_message', identity];
  if (message.result.session !== request.result?.session || message.result.job !== request.result?.job) {
    return ['correlation_mismatch', 'the released identity is not the one the release named'];
  }
  if (!RELEASED_HOW.has(message.how) || typeof message.repeated !== 'boolean') {
    return ['malformed_message', 'how and repeated are not a recorded release'];
  }
  // A first release records what it asked for; a repeat reports the record.
  if (!message.repeated && message.how !== request.how) {
    return ['malformed_message', 'a first release recorded another disposition than it asked for'];
  }
  return null;
}

export const REPORT_SECTIONS = Object.freeze(['sources', 'artifacts', 'members', 'identities', 'diagnostics']);
const REPORT_SECTION_SET = new Set(REPORT_SECTIONS);

function isSafeCount(value) {
  return Number.isSafeInteger(value) && value >= 0;
}

// Why a report reply names other than the result its request named, or null.
function reportIdentityProblem(message, request) {
  if (message.job_id !== request.job_id) return ['correlation_mismatch', 'job_id does not match the requested job'];
  const identity = resultIdentityProblem(message.result);
  if (identity) return ['malformed_message', identity];
  if (message.result.session !== request.result?.session || message.result.job !== request.result?.job) {
    return ['correlation_mismatch', 'the report is not of the result the request named'];
  }
  return null;
}

// Why a report summary is not the worker's compact summary, or null: its
// operation, project, state and counts, nothing of the report's pages.
function reportSummaryProblem(summary) {
  if (!isPlainObject(summary) || typeof summary.operation !== 'string' || typeof summary.state !== 'string'
    || !Number.isSafeInteger(summary.project) || !isPlainObject(summary.counts)
    || !Object.values(summary.counts).every(isSafeCount)
    || ![summary.outputs, summary.sources, summary.members, summary.diagnostics, summary.conditions, summary.bytes]
      .every(isSafeCount)) {
    return 'summary is not a report summary';
  }
  return null;
}

// Returns why a `report_published` reply does not match its contract for
// `request`, as [code, reason], or null.
function publishedReplyProblem(message, request) {
  const identity = reportIdentityProblem(message, request);
  if (identity) return identity;
  if (typeof message.replayed !== 'boolean') return ['malformed_message', 'replayed is not a boolean'];
  const summary = reportSummaryProblem(message.summary);
  return summary ? ['malformed_message', summary] : null;
}

// Returns why a `report_page` reply does not match its contract for
// `request`, as [code, reason], or null: a page of the section asked for,
// its items, the section's total and the next cursor, null at its end.
function reportPageReplyProblem(message, request) {
  const identity = reportIdentityProblem(message, request);
  if (identity) return identity;
  if (message.section !== request.section || !REPORT_SECTION_SET.has(message.section)) {
    return ['correlation_mismatch', 'the page is not of the section the request named'];
  }
  if (!Array.isArray(message.items) || !isSafeCount(message.total)) {
    return ['malformed_message', 'items and total are not a page of a section'];
  }
  const { next } = message;
  if (next !== null && !(isPlainObject(next) && isSafeCount(next.position) && isSafeCount(next.offset))) {
    return ['malformed_message', 'next is not null or a cursor'];
  }
  const summary = reportSummaryProblem(message.summary);
  return summary ? ['malformed_message', summary] : null;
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
  // Present once retirement began, which stops admission for good.
  const { retirement } = message;
  if (retirement !== undefined && (!isPlainObject(retirement) || admission !== 'stopping'
    || ![retirement.remaining_ms, retirement.issuing, retirement.writing].every(isCount)
    || retirement.writing > running || (running === 0 && retirement.issuing !== 0))) {
    return ['malformed_message', 'retirement is not a report of a stopping engine'];
  }
  return null;
}

// Returns why a records-only recovery reply does not match its contract for
// `request`, as [code, reason], or null. Only the shape the client relies on
// is checked; the worker alone decides what the records hold.
function recoveryReplyProblem(message, request) {
  const isNext = (value) => value === null || isCount(value);
  if (message.type === 'backup_list') {
    const { entries, total, newer, older, next, previous, verification_counts: counts } = message;
    const limit = request.limit;
    // Every managed Backup is counted once, those of the page among them.
    const counted = isPlainObject(counts) && Object.keys(counts).length === VERIFICATION_STATUSES.length
      && VERIFICATION_STATUSES.every((status) => isCount(counts[status]))
      && VERIFICATION_STATUSES.reduce((sum, status) => sum + counts[status], 0) === total;
    const isKey = (key) => isPlainObject(key) && typeof key.name === 'string' && Number.isSafeInteger(key.modified_ms);
    // The page lies within the counts, and only the side away from its
    // cursor may leave entries out of a full page.
    if (!Array.isArray(entries) || ![total, newer, older].every(isCount) || entries.length > limit
      || newer + older + entries.length !== total
      || !entries.every((entry) => isBackupEntry(entry) && isVerification(entry.verification))
      || !counted
      || VERIFICATION_STATUSES.some((status) => entries.filter((entry) => entry.verification.status === status).length > counts[status])
      || !(next === null || isKey(next)) || !(previous === null || isKey(previous))
      || (next !== null) !== (older > 0 && entries.length > 0)
      || (previous !== null) !== (newer > 0 && entries.length > 0)
      || (next !== null && next.name !== entries.at(-1).filename)
      || (previous !== null && previous.name !== entries[0].filename)
      || ((request.before ? newer : older) > 0 && entries.length !== limit)) {
      return ['malformed_message', 'Backup listing page is not consistent'];
    }
    return null;
  }
  if (message.type === 'backup_inspect') {
    const { filename, entry, verification } = message;
    if (filename !== request.filename) return ['correlation_mismatch', 'Backup inspection names another Backup'];
    const absent = entry === null && verification === null;
    if (!absent && !(isBackupEntry(entry) && entry.filename === filename && isVerification(verification)
      && isMessageList(verification.errors) && (verification.errors.length > 0) === (verification.status === 'failed'))) {
      return ['malformed_message', 'Backup inspection is not consistent'];
    }
    return null;
  }
  if (message.type === 'recovery_view') {
    const { page } = message;
    if (!isPlainObject(page) || typeof page.processing_restricted !== 'boolean' || !isUnadoptedLegacy(page.unadopted_legacy)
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

// Returns why a `read` reply does not match its contract for `request`, as
// [code, reason], or null. A records-only read request is only accepted;
// `read_query` reports the read named, and `read_release` releases it.
function readReplyProblem(message, request) {
  const { read_id: readId, state } = message;
  if (!isJobId(readId)) return ['malformed_message', 'read_id is not an integer from 1 to 2^53-1'];
  if (!READ_STATES.has(state)) return ['malformed_message', `state ${JSON.stringify(state)} is not a read state`];
  // A correlated session issues the read's owner with its acceptance only.
  if (message.owner !== undefined && (!READ_REQUESTS.has(request.type) || !isCanonicalDecimal(message.owner))) {
    return ['malformed_message', 'owner is not a canonical owner token of an accepted read'];
  }
  if (READ_REQUESTS.has(request.type)) {
    return state === 'pending' ? null : ['malformed_message', 'an accepted read is not reported pending'];
  }
  if (readId !== request.read_id) {
    return ['correlation_mismatch', `read_id ${readId} does not match the requested read ${JSON.stringify(request.read_id)}`];
  }
  if (request.type === 'read_release') {
    return state === 'released' ? null : ['malformed_message', 'a released read is not reported released'];
  }
  if (state === 'released') return ['malformed_message', 'a queried read is reported released'];
  if (state === 'completed' ? !isPlainObject(message.result) : message.result !== undefined) {
    return ['malformed_message', 'result must be an object exactly when the read completed'];
  }
  if (state === 'failed'
    ? !isPlainObject(message.error) || typeof message.error.code !== 'string' || message.error.code === ''
      || typeof message.error.message !== 'string'
    : message.error !== undefined) {
    return ['malformed_message', 'error must be { code, message } exactly when the read failed'];
  }
  return null;
}

// Returns why a `read_page` reply is not the page `request` asked for, or
// null. Whether the page belongs to its result is its consumer's to check.
function readPageReplyProblem(message, request) {
  const { read_id: readId, offset, next, records } = message;
  if (readId !== request.read_id || offset !== request.offset) {
    return ['correlation_mismatch', 'the page is not the one requested'];
  }
  if (!Number.isSafeInteger(next) || next <= offset || !Array.isArray(records) || records.length === 0
    || !records.every((record) => Array.isArray(record) && record.length > 0)) {
    return ['malformed_message', 'read page is not consistent'];
  }
  return null;
}

/**
 * The size in bytes of the paged result a completed read retains, from its
 * `result`: the pages of `read_page` end exactly there.
 */
export function readPagedResult(result) {
  if (!isPlainObject(result) || result.delivery !== 'paged' || result.format !== SNAPSHOT_FORMAT
    || !Number.isSafeInteger(result.bytes) || result.bytes < 0 || result.bytes > SNAPSHOT_BYTES) {
    throw new WorkerProtocolError('unsupported_message', 'a completed read does not retain a paged result this client reads');
  }
  return result.bytes;
}

// Returns why an `asset_presence` result, the one catalogue answer that is no
// paged result, is not what the worker answers, or null.
// An owner's operation, as the worker tells it: of the one asked for, if any.
function isCreationStanding(standing, operationId) {
  return isPlainObject(standing) && typeof standing.operation_id === 'string' && typeof standing.disposition === 'string'
    && typeof standing.state === 'string' && typeof standing.current_timeline === 'boolean'
    && [standing.issued_at, standing.admission_deadline].every(Number.isSafeInteger)
    && (standing.result === null || (isPlainObject(standing.result) && typeof standing.result.state === 'string'))
    && (operationId === undefined || standing.operation_id === operationId);
}

function creationReadProblem(message, request) {
  if (request.type === 'creation_status') {
    const { standing } = message;
    return standing === null || isCreationStanding(standing, request.operation_id)
      ? null : ['malformed_message', 'standing is not the operation asked for'];
  }
  const { operations, more, counts } = message;
  const consistent = Array.isArray(operations) && operations.length <= request.limit
    && operations.every((operation) => isCreationStanding(operation) && [0, 1, 2].includes(operation.rank))
    && typeof more === 'boolean' && (!more || operations.length > 0)
    && isPlainObject(counts) && isCount(counts.accepted) && isCount(counts.unused);
  return consistent ? null : ['malformed_message', 'the page of operations is not consistent'];
}

function presenceProblem(result) {
  return typeof result.present === 'boolean' ? null : ['malformed_message', 'present is not a boolean'];
}

// What each operation of `publication_read` tells, and nothing beside it.
const PUBLICATION_ANSWERS = Object.freeze({
  publication: ({ publication, ...rest }) => (publication === null || isPublication(publication)) && !Object.keys(rest).length,
  intent: ({ intent, ...rest }) => (intent === null || isPublicationIntent(intent)) && !Object.keys(rest).length,
  intents: ({ intents, more, ...rest }) => Array.isArray(intents) && intents.every(isPublicationIntent)
    && typeof more === 'boolean' && (!more || intents.length > 0) && !Object.keys(rest).length,
  protected: ({ protected: held, ...rest }) => typeof held === 'boolean' && !Object.keys(rest).length,
  lifecycle: ({ lifecycle, ...rest }) => isStoredRecord(lifecycle) && !Object.keys(rest).length,
  import_page: ({ images, ...rest }) => isImagePage(images) && !Object.keys(rest).length,
  rebuild: ({ rebuild, policy_current: current, ...rest }) => isStoredRecord(rebuild) && typeof current === 'boolean' && !Object.keys(rest).length,
  rebuild_page: ({ images, ...rest }) => isImagePage(images) && !Object.keys(rest).length,
});

// A record is told as the text it is stored as, whose form is part of it.
const isStoredRecord = (told) => told === null || (typeof told === 'string' && told.startsWith('{'));
const isImagePage = (told) => Array.isArray(told)
  && told.every((image) => isPlainObject(image) && Number.isSafeInteger(image.id) && Number.isSafeInteger(image.project_id));

// Of a publication only its shape is checked here: what one is, its client knows.
const isPublication = (told) => isPlainObject(told) && isPlainObject(told.derivatives)
  && Object.values(told.derivatives).every(isPlainObject);

const isPublicationIntent = (told) => isPlainObject(told) && Number.isSafeInteger(told.project_id) && Number.isSafeInteger(told.asset_id)
  && ['intent_id', 'candidate_directory_name', 'staging_directory_name', 'expected_revision', 'created_at'].every((name) => typeof told[name] === 'string')
  && (told.previous_directory_name === null || typeof told.previous_directory_name === 'string');

function publicationReadProblem({ type, ...told }, request) {
  return PUBLICATION_ANSWERS[request.operation]?.(told) ? null : ['malformed_message', `it does not answer "${request.operation}"`];
}

/** The catalogue read that looks at a project directory's ownership (crate::ownership::recovery::READ). */
export const OWNERSHIP_READ = 'ownership_recovery';

/**
 * Whether the request `type` with `fields` is that read: the one of the
 * catalogue that waits for the projects' storage and is answered whole.
 */
export function isOwnershipRead(type, fields) {
  return type === 'catalogue_projects' && fields?.read === OWNERSHIP_READ;
}

function ownershipProblem({ recovery }, request) {
  if (recovery === null) return null;
  const consistent = isPlainObject(recovery) && request.subject === `project:${recovery.project_id}`
    && ['none', 'retry-later', 'blocked', 'recover'].includes(recovery.action) && typeof recovery.reason === 'string'
    && (recovery.action === 'recover') === (typeof recovery.plan === 'string') && /^[0-9a-f]{32}$/.test(recovery.status_version);
  return consistent ? null : ['malformed_message', 'it is not the ownership of the project asked for'];
}

// What a scan carrying out the request `requestJob` retained established of
// it, or null where that is not what the worker answers.
function scannedReconciliation(told, requestJob) {
  if (!isPlainObject(told) || told.request_job !== requestJob || typeof told.operation_id !== 'string' || !DIGEST.test(told.operation_id)
    || typeof told.acceptance !== 'boolean' || typeof told.coverage !== 'string' || !SCAN_COVERAGE.test(told.coverage)
    || !['complete', 'incomplete'].includes(told.project_coverage)) return null;
  return Object.freeze({
    operationId: told.operation_id,
    acceptance: told.acceptance,
    coverage: told.coverage,
    projectCoverage: told.project_coverage,
  });
}

/**
 * What the terminal reply `reply` of a job of kind `kind` reports of the scan
 * of `projectId`, asked for with `requestJob` or null: with `code` null, the
 * counts of what it reconciled and, exactly for a requested reconciliation,
 * `reconciliation`; otherwise why it reconciled nothing. A job that was
 * stopped, or ended without a result, tells so by `SCAN_STOPPED` and
 * `SCAN_OUTCOME_UNKNOWN`. Its result decides, not its state: a stop accepted
 * once the reconciliation had committed undoes nothing.
 */
export function readProjectScan(reply, { projectId, requestJob = null, kind = PROJECT_SCAN }) {
  const invalid = (reason) => new WorkerProtocolError('malformed_message', `worker sent an invalid project scan: ${reason}`);
  if (reply.kind !== kind || reply.project !== `${SCAN_LANE}${projectId}`) {
    throw new WorkerProtocolError('correlation_mismatch', 'the job is not the scan of the project asked for');
  }
  if (!['succeeded', 'failed', 'cancelled'].includes(reply.state)) throw invalid('it has not ended');
  if (reply.result === undefined) {
    if (reply.state === 'succeeded') throw invalid('it succeeded without a result');
    return Object.freeze(reply.state === 'cancelled'
      ? { code: 'SCAN_STOPPED', detail: null } : { code: 'SCAN_OUTCOME_UNKNOWN', detail: reply.failure });
  }
  const told = reply.result[PROJECT_SCAN];
  if (!isPlainObject(told) || told.project !== projectId) throw invalid('its result is not of the project asked for');
  if (told.outcome === 'failed') {
    if (reply.state !== 'failed' || !SCAN_FAILURES.has(told.code) || !['string', 'undefined'].includes(typeof told.detail)) {
      throw invalid('its failure is not one of a scan');
    }
    return Object.freeze({ code: told.code, detail: told.detail ?? null });
  }
  if (told.outcome !== 'completed' || reply.state === 'failed') throw invalid('it names no outcome of its state');
  if (!SCAN_COUNTS.every((name) => isCount(told[name]))) throw invalid('its counts are not complete');
  const reconciliation = requestJob === null ? null : scannedReconciliation(told.reconciliation, requestJob);
  if ((requestJob === null) !== (told.reconciliation === undefined) || (requestJob !== null && reconciliation === null)) {
    throw invalid('its coverage is not of the reconciliation asked for');
  }
  return Object.freeze({ code: null, ...Object.fromEntries(SCAN_COUNTS.map((name) => [name, told[name]])), reconciliation });
}

/**
 * How the job of the terminal reply `reply` ended recording the timing of the
 * application's own scans: `{ outcome, refusal, failure }`.
 */
export function readScanSchedule(reply) {
  const told = reply.result?.[SCAN_SCHEDULE];
  const nullable = (value) => value === null || typeof value === 'string';
  if (reply.kind !== SCAN_SCHEDULE || (reply.result !== undefined && !isPlainObject(told))) {
    throw new WorkerProtocolError('malformed_message', 'the job does not record the timing of the project scans');
  }
  if (told === undefined) return Object.freeze({ outcome: 'failed', refusal: null, failure: reply.failure ?? reply.state });
  if (!['committed', 'refused', 'failed', 'uncertain'].includes(told.outcome) || !nullable(told.refusal) || !nullable(told.failure)) {
    throw new WorkerProtocolError('malformed_message', 'the timing of the project scans was recorded with no outcome');
  }
  return Object.freeze({ outcome: told.outcome, refusal: told.refusal, failure: told.failure });
}

// Why the answer to the submission `request` that no scan was made is not one, or null.
function skippedReplyProblem(message, request) {
  return message.project === request.project && message.outcome === SKIPPED_ACTIVE && message.job_id === undefined && message.owner === undefined
    ? null : ['malformed_message', 'it does not say that the project asked for has a scan'];
}

/**
 * Validates the `result` of a completed read against the records-only
 * request `request` (as built by jobRequestMessage) that the read was
 * accepted for, and returns its fields without `type`.
 */
export function readReadResult(result, request) {
  const expected = isOwnershipRead(request?.type, request) ? OWNERSHIP_READ : READ_REQUESTS.get(request?.type);
  if (expected === undefined) {
    throw new WorkerProtocolError('malformed_message', `"${request?.type}" is not answered by a read`);
  }
  if (!isPlainObject(result) || result.type !== expected) {
    throw new WorkerProtocolError('unsupported_message', `a completed read is not a "${expected}" result`);
  }
  let problem;
  if (expected === OWNERSHIP_READ) problem = ownershipProblem(result, request);
  else if (CATALOGUE_REQUESTS.has(request.type)) problem = presenceProblem(result);
  else if (CREATION_READS.has(request.type)) problem = creationReadProblem(result, request);
  else if (request.type === HEALTH_READ) problem = Object.keys(result).length === 1 ? null : ['malformed_message', 'it tells more than that the database answers'];
  else if (request.type === PUBLICATION_READ) problem = publicationReadProblem(result, request);
  else problem = recoveryReplyProblem(result, request);
  if (problem) {
    const [code, reason] = problem;
    throw new WorkerProtocolError(code, `worker sent an invalid "${expected}" result: ${reason}`);
  }
  const { type, ...fields } = result;
  return Object.freeze(fields);
}

// Validates the reply to `request`, a job request built by jobRequestMessage,
// and returns the reply's fields without `type` and `id`. A worker error frame
// carrying the request's id is thrown as WorkerErrorResponse; any other error
// frame is a correlation failure, never a rejection of this request. These
// checks only refuse replies outside the worker's reply contract: the worker
// alone decides job state.
// The states each authentication request may report, and the release ends.
const AUTH_STATES = new Map([
  ['auth_begin', new Set(['assembling', 'pending'])],
  ['auth_input', new Set(['assembling', 'pending'])],
  ['auth_query', new Set(['assembling', 'pending', 'completed'])],
  ['auth_release', new Set(['released'])],
  ['auth_resolve', new Set(['pending'])],
]);
const AUTH_RELEASES = new Set(['consumed', 'surrendered', 'cancelled']);

// Returns why an `auth` reply does not match the worker's reply contract for
// `request`, as [code, reason], or null. A completed result is checked only
// for its typed outcome: its members are the caller's to read.
function authReplyProblem(message, request) {
  const { auth_id: authId, state, owner, result, how } = message;
  if (!isRequestId(authId)) return ['malformed_message', 'auth_id is not an integer from 0 to 2^53-1'];
  if (request.type !== 'auth_begin' && authId !== request.auth_id) {
    return ['correlation_mismatch', `auth_id ${authId} does not match ${request.auth_id}`];
  }
  if (!AUTH_STATES.get(request.type).has(state)) return ['malformed_message', `state ${JSON.stringify(state)} does not answer "${request.type}"`];
  if ((request.type === 'auth_begin') !== isCanonicalDecimal(owner)) {
    return ['malformed_message', 'only an acceptance names its request\'s canonical owner token'];
  }
  if ((state === 'completed') !== (isPlainObject(result) && typeof result.outcome === 'string')) {
    return ['malformed_message', 'only a completed request carries a result with a typed outcome'];
  }
  if ((state === 'released') !== AUTH_RELEASES.has(how)) return ['malformed_message', 'only a release reports how it ended'];
  if (request.type === 'auth_release' && how === 'consumed' && request.how !== 'consumed') {
    return ['malformed_message', 'a release reported consumption it was not asked for'];
  }
  return null;
}

export function readJobReply(message, request) {
  if (!isPlainObject(request)) {
    throw new WorkerProtocolError('malformed_message', 'the job request must be an object');
  }
  const { id: expectedId, type: requestType } = request;
  assertRequestId(expectedId, 'the expected request id');
  const admitted = JOB_REQUESTS.get(requestType);
  if (admitted === undefined) {
    throw new WorkerProtocolError('malformed_message', `"${requestType}" is not a job request type`);
  }
  // Only the submission of the application's own scan may make no job.
  const skipped = requestType === SCAN_SUBMIT && request.operation === 'project' && message.type === SCAN_SKIPPED;
  const replyType = skipped ? SCAN_SKIPPED : admitted;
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
  if (skipped) problem = skippedReplyProblem(message, request);
  else if (replyType === 'job') problem = jobReplyProblem(message, request);
  else if (replyType === 'engine') problem = engineReplyProblem(message, requestType);
  else if (replyType === 'read') problem = readReplyProblem(message, request);
  else if (replyType === 'read_page') problem = readPageReplyProblem(message, request);
  else if (replyType === 'job_status') problem = statusReplyProblem(message, request);
  else if (replyType === 'result_released') problem = releasedReplyProblem(message, request);
  else if (replyType === 'report_published') problem = publishedReplyProblem(message, request);
  else if (replyType === 'report_page') problem = reportPageReplyProblem(message, request);
  else if (replyType === 'report_released') problem = reportIdentityProblem(message, request);
  else if (replyType === 'auth') problem = authReplyProblem(message, request);
  // A result page is validated incrementally where it is consumed, never decoded whole.
  else if (replyType === 'result_page') problem = ['unsupported_message', 'a result page is consumed incrementally'];
  else problem = recoveryReplyProblem(message, request);
  if (problem) {
    const [code, reason] = problem;
    throw new WorkerProtocolError(code, `worker sent an invalid "${replyType}" reply: ${reason}`);
  }
  const { type, id, ...fields } = message;
  return Object.freeze(fields);
}
