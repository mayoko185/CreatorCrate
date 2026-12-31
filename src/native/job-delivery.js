/**
 * Delivery of native jobs over one worker connection, shared by the thin
 * Node.js clients of that connection (src/native/processing-client.js and
 * src/native/recovery.js). The worker decides admission, ordering, execution,
 * project grants and outcomes; this module only relays requests, observes
 * the worker's snapshots and takes the Node.js coordination a selected job
 * needs. It keeps no job state beyond what one delivery needs to communicate.
 *
 * Order. In a gated session (the production composition) a job is submitted
 * and waits in the worker's queue without any Node.js coordination. Once the
 * worker selects it, the job holds its execution slot and project grant at
 * its execution gate; only then is the project's existing operation
 * coordination (`runAsync`) taken, and inside it the caller's `prepare`
 * validates the project and builds the specification from the application's
 * current state. Its actual size and affected paths are declared to the gate
 * with the first `job_proceed` page, the worker validating them against its
 * limits, and the specification is delivered in pages under that declaration,
 * the last authorizing execution. Registration rounds the job presents are
 * attempted inside that same coordination. The coordination is released once
 * the job is seen terminal (and any result it held released), or once the
 * worker's exit is confirmed: never on a timeout or a lost reply alone, and
 * never while the delivery's own Node.js work is still running. Every native
 * grant is taken before the Node.js coordination, so the two cannot deadlock.
 * A category deletion takes no coordination at all: its durable admission
 * alone keeps it apart from every conflicting effect, so it neither waits for
 * nor holds up the project's processing.
 *
 * A transitional legacy body (Conversion or Workflow Prompt, until their
 * migration) is a gated job like any other, authorized with an empty
 * specification. It is started here, inside the same coordination, only once
 * the worker reports its job executing at its gate, so a stop the worker
 * accepted before that keeps it from starting. Once started it runs to
 * completion: nothing here interrupts it, and the coordination is not
 * released before it has finished, whatever happens to the worker session.
 * Its progress and its own outcome are then reported for the worker to
 * settle the job from; a worker exit is never taken for that outcome.
 *
 * An ungated session (the recovery qualification composition) has no gate to
 * wait at: there the caller takes the coordination before submitting, as such
 * a job runs as soon as it is selected.
 *
 * The worker alone limits admission; reservations account for the
 * deliveries outstanding, from before submission until they finish.
 *
 * Exchanges. The connection carries many requests at once over correlated
 * exchanges (src/native/worker-supervisor.js). Every admission and every
 * accepted read issues an owner token, which this channel keeps and presents
 * with every later request about that job or read; presenting it makes the
 * request protected: its status, transitions, gate pages, reports, result
 * retrieval and release travel in exchanges new work and status queries can
 * never occupy. Only an admission or acceptance this channel received issues
 * an owner; a caller naming a job or read number grants nothing. Every reply
 * is handed to its caller's `consume` and stays charged to its decoding
 * allowance until that has finished; replies a delivery keeps between polls
 * are held the same way and released as they are replaced. A slow caller, a
 * closed browser or a lost HTTP response cancels nothing: only an explicit
 * cancellation does.
 *
 * Capacity (CAP-01). Control a delivery or read owns, for work already
 * accepted, is never refused here: it waits for its protected exchange, and
 * what bounds it is what admits that work. Deliveries are capped
 * (`reserve`), and reads in flight are capped at the worker's read capacity,
 * Backup reads at the worker's Backup read share of it.
 * Every submission reserves one of the session's 256 active delivery owners
 * before it is written, bound to the job its acceptance issues; the owner
 * ends with the job record's release (`job_release`, which passes a borne
 * result to its own retained-result owner) or once the worker no longer
 * records the job, never because the job is terminal alone. A delivery that
 * releases (`delivery.release`) does so whether its job settled served or
 * while still queued; a caller that keeps the record held, as a
 * reconciliation keeps its request, releases it itself. With every owner
 * held, new work waits and is answered busy like the worker's
 * `delivery_capacity`; releasing an owner is control of accepted work and
 * needs no grant.
 * A status query that no delivery owns (`query`) is shared by every caller
 * asking for the same job while it waits to be written, up to 64 callers; at
 * most 64 such queries exist at once, each from its creation until every one
 * of its callers has finished consuming its answer (4 096 callers in all), so
 * successive waves of callers never accumulate answers beyond that. A query
 * a web request causes is authorized from that request's own evidence and is
 * never shared: it takes one of the 64 queries by itself. New work
 * waits in the connection's bounded queue, and a submission or read the
 * worker refuses for capacity is asked again, briefly, within a bounded
 * admission wait. Only unaccepted work and independent status are ever
 * answered as temporarily busy (`native_busy`): beyond those bounds, before
 * anything was sent, or once the wait ends; nothing was admitted, and the
 * caller may try again. A busy answer never retires the session or presents
 * a job as interrupted.
 *
 * Results. A job that bears an owned result reports it by compact
 * `job_status` (`followResult`); its delivery owner passes ownership to the
 * result with `job_release`, and the result is then held, unexpiring, until
 * it is acknowledged or explicitly surrendered (`RetainedResult`). It is
 * consumed page by page into an explicit server-owned destination
 * (src/native/result-consumer.js), one page at a time; it is acknowledged
 * only after a complete validated traversal, the destination's explicit
 * successful finish and the confirmed publication of its report
 * (`result_publish_report`: the worker's native report store, or its
 * confirmed absence for a job that reserved none). A publication whose reply
 * was lost leaves the report uncertain until asked again; nothing is
 * acknowledged meanwhile. A published report is read a page at a time
 * (`report_read`) and is the worker's to evict once its result is released;
 * this channel only remembers which jobs had one. Neither a page's arrival, a resolved Promise, a
 * delivery attempt, a disconnected browser nor retirement acknowledges or
 * surrenders anything.
 *
 * Retirement (AP-10, AR-04, D3-2-R8). A connected shutdown has one budget,
 * measured on this process's monotonic clock from the moment it begins;
 * nothing extends it. Admission is fenced at once, before anything waits:
 * new work not yet written is refused as never sent. The worker is given
 * what remains less what this side keeps to end its process (`engine_shutdown`
 * `budget_ms`, in the dedicated retirement exchange), but nothing waits for
 * that request to be written or answered. Deliveries are awaited until the
 * worker's deadline, then the connection is closed and the process's exit
 * awaited, escalating to signals, by the shutdown's deadline. The shutdown
 * reports what it established: whether the exit was confirmed, whether and
 * how the worker answered its retirement, and every delivery still
 * outstanding, which keeps its coordination until the exit is confirmed,
 * however late.
 *
 * Failure. A worker refusal of a submission admitted nothing, nor did a
 * request refused before it was written (`sent: false`). A job record the
 * worker no longer has was pruned once terminal, as its retention allows:
 * that job no longer runs, and only what this delivery authorized tells
 * whether it may have executed; its outcome is not invented. A worker denying
 * that it ever issued an admitted job contradicts itself, and like any other
 * failure once a submission was sent ends the worker session: the connection
 * is closed and its exit awaited without a deadline, and the job is reported
 * as interrupted with its outcome unknown. Nothing here restarts the worker,
 * replays a request that may have been received or falls back to another
 * execution path; once retired, the connection refuses every further
 * delivery.
 */
import { AsyncLocalStorage } from 'node:async_hooks';
import {
  ADMISSIONS, HELPER_CHANGE, ISSUANCE_REQUESTS, NOTIFICATION_PROCEED, NOTIFICATION_SUBMIT, OBSERVATIONS, READ_REQUESTS, SCAN_PROCEED, SCAN_SUBMIT, isOwnershipRead,
  WorkerErrorResponse, readPagedResult, readReadResult,
} from './worker-protocol.js';
import { authorityAction, authorityTarget, currentRequestAuthority } from './request-authority.js';
import { NODE_COMMUNICATION, NativeWorkerError } from './worker-supervisor.js';
import { ResultConsumption, ResultConsumptionError } from './result-consumer.js';

const TERMINAL = new Set(['succeeded', 'failed', 'cancelled']);
// Status query intervals while an issuance job runs, in milliseconds.
const ISSUANCE_POLL_MS = [0, 1, 2, 5, 10, 20, 50];
// The most results the worker retains at once (jobs::PRODUCTION_RESULT_SLOTS),
// and so the most published reports worth remembering here.
const REPORT_INDEX = 256;

// A report page's frame, as the worker writes it: its envelope, then
// `"report":{"section":...,"total":...,"next":...,"summary":{...},"items":[...]}`
// last, with `items` last in it. The envelope and the page's head are parsed
// (both bounded, under REPORT_HEAD_BYTES); the items are never decoded here.
const REPORT_MEMBER = Buffer.from(',"report":{"section":');
const ITEMS_MEMBER = Buffer.from(',"items":[');
const REPORT_HEAD_BYTES = 8192;

function malformedPage(message) {
  return new NativeWorkerError('protocol_error', `invalid report page: ${message}`);
}

function safeCount(value) {
  return Number.isSafeInteger(value) && value >= 0;
}

/**
 * The report object of one raw `report_page` frame `payload` (a Buffer),
 * checked against the exchange it answers (`id`) and what was asked (`jobId`,
 * `result`, `section`): `{ section, total, next, summary, body }`, where `body`
 * is a new Buffer holding the report object's JSON exactly as the worker wrote
 * it, items included, copied once. Anything else is a protocol error.
 */
export function reportPageOf(payload, { id, jobId, result, section }) {
  const at = payload.indexOf(REPORT_MEMBER);
  const itemsAt = at < 0 ? -1 : payload.indexOf(ITEMS_MEMBER, at);
  const end = payload.length;
  if (at < 0 || itemsAt < 0 || at > REPORT_HEAD_BYTES || itemsAt - at > REPORT_HEAD_BYTES) {
    throw malformedPage('its envelope or head is missing or too large');
  }
  if (end < 3 || payload[end - 1] !== 0x7d || payload[end - 2] !== 0x7d || payload[end - 3] !== 0x5d) {
    throw malformedPage('it does not end with its items');
  }
  let envelope;
  let head;
  try {
    envelope = JSON.parse(`${payload.toString('utf8', 0, at)}}`);
    head = JSON.parse(`${payload.toString('utf8', at + 10, itemsAt)}}`);
  } catch (err) {
    throw malformedPage(err.message);
  }
  if (envelope.type !== 'report_page' || envelope.id !== id || envelope.job_id !== jobId
    || envelope.result?.session !== result?.session || envelope.result?.job !== result?.job) {
    throw malformedPage('it does not answer this request');
  }
  const next = head.next;
  if (head.section !== section || !safeCount(head.total)
    || !(next === null || (next && safeCount(next.position) && safeCount(next.offset)))
    || head.summary === null || typeof head.summary !== 'object' || Array.isArray(head.summary)) {
    throw malformedPage('its head is not a page of the section asked for');
  }
  const body = Buffer.allocUnsafe(end - 1 - (at + 10));
  payload.copy(body, 0, at + 10, end - 1);
  return Object.freeze({ section: head.section, total: head.total, next, summary: head.summary, body });
}
// Provisional internal bounds (RS-01), not product limits. Deliveries a
// channel serves at once: the worker's active delivery owners
// (protocol/owners.rs ACTIVE_DELIVERY), so the worker, not this bound,
// refuses jobs under ordinary load.
const MAX_DELIVERIES = 256;
// Active delivery owners this channel tracks at once, those reserved for a
// submission that may yet be accepted included: the worker's active-delivery
// descriptors (ACTIVE_DELIVERY), which D3-DEC21 accounts for (N4). A
// submission is written only with one reserved, so the worker can never
// accept a job whose owner this channel could not track.
const ACTIVE_OWNERS = 256;
// Reads in flight: the worker's read capacity (READS in jobs/resources.rs),
// so the worker never refuses one for capacity; and reads waiting for a slot.
const READS_IN_FLIGHT = 8;
const MAX_READ_WAITERS = 64;
// Backup reads, whose listing passes the whole Backup directory, and the look
// at a project directory's ownership, which waits for storage too: in flight, the worker's Backup read share (BACKUP_READS in reads.rs), so the worker
// never refuses one for capacity either; waiting, the same share of the
// waiting places. Ordinary reads always keep the rest of both, and a slot is
// handed to the oldest waiter that may take it, so no ordinary read waits
// behind a Backup read that may not be sent yet.
const BACKUP_READ_TYPES = new Set(['backup_list', 'backup_inspect']);
const BACKUP_READS_IN_FLIGHT = 4;
const MAX_BACKUP_READ_WAITERS = 32;
// Reads whose complete result the worker retains and delivers in pages: in
// flight, the worker's share for them (PAGED_READS in jobs/resources.rs);
// waiting, half of the waiting places. Every other read keeps the rest.
const PAGED_READS_IN_FLIGHT = 4;
const MAX_PAGED_READ_WAITERS = 32;
// The shares of the read slots and waiting places, by what a read is.
const READ_SHARES = Object.freeze({
  ordinary: Object.freeze({ inFlight: READS_IN_FLIGHT, waiting: MAX_READ_WAITERS }),
  backup: Object.freeze({ inFlight: BACKUP_READS_IN_FLIGHT, waiting: MAX_BACKUP_READ_WAITERS }),
  paged: Object.freeze({ inFlight: PAGED_READS_IN_FLIGHT, waiting: MAX_PAGED_READ_WAITERS }),
});
// How soon a paged read is asked for again while it runs: most take a few
// milliseconds.
const PAGED_POLL_MS = [0, 1, 2, 5, 10, 20];
// Status queries no delivery owns, held at once from their creation until
// every caller sharing them has consumed the answer, and the callers sharing
// each of them.
const MAX_INDEPENDENT_QUERIES = 64;
const MAX_QUERY_SHARERS = 64;
const MAX_SUBSCRIBERS = MAX_INDEPENDENT_QUERIES * MAX_QUERY_SHARERS;
// How long a submission or read the worker refuses for capacity is asked
// again before it is answered as busy, and how often. Provisional (RS-01).
const ADMISSION_WAIT_MS = 2000;
const ADMISSION_RETRY_MS = 50;
// The worker's refusals of new work for capacity: temporary, nothing admitted,
// so new work refused so may be asked again within the admission wait.
// `exchange_capacity` is not one: a client within its granted exchanges is
// never refused for it, so such a refusal is answered, never asked again.
const CAPACITY_REFUSALS = new Set(['capacity_reached', 'read_capacity', 'delivery_capacity']);
// Independent status refused for want of room is answered busy, nothing done.
const BUSY_REFUSALS = new Set([...CAPACITY_REFUSALS, 'exchange_capacity']);
// How often a read whose result expired before it was retrieved is asked
// again: a read establishes nothing, so asking again is safe.
const READ_REACQUISITIONS = 2;
// A connected shutdown's budget when its caller names none: within the
// 10-second stop allowance Docker gives by default. Provisional (RS-01).
export const RETIREMENT_BUDGET_MS = 9000;
// What the worker keeps between its own retirement deadline and its exit:
// its report, its store's close and the end of its process.
const EXIT_MARGIN_MS = 500;
// The worker's exit status when its retirement did not complete by its
// deadline (main.rs).
const INCOMPLETE_RETIREMENT = 3;
// Page data, as JSON-encoded in the request, stays below the 64 KiB frame
// limit with room for the request's other fields, the declaration included.
const PAGE_DATA_BYTES = 60 * 1024;
// Refusals of a delivered page or its declaration; each leaves the gate as it was.
const PAGE_REFUSALS = new Set([
  'gate_mismatch', 'limit_exceeded', 'specification_declared', 'specification_undeclared',
  'specification_out_of_order', 'specification_too_large', 'specification_incomplete',
  'specification_unavailable',
]);
// Requests about one job that its delivery owner presents its token with.
const OWNED_JOB_REQUESTS = new Set([
  'job_query', 'job_status', 'job_proceed', NOTIFICATION_PROCEED, SCAN_PROCEED, 'job_cancel', 'job_abandon', 'job_registration', 'job_report',
  'job_release', 'recovery_result',
]);
const OWNED_READ_REQUESTS = new Set(['read_query', 'read_page', 'read_release']);

export class NativeJobError extends Error {
  constructor(code, message, { cause, jobId } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeJobError';
    this.code = code;
    if (jobId !== undefined) this.jobId = jobId;
  }
}

// The projects whose coordination the current asynchronous context holds for
// a selected job. A submission from inside it would wait for a selection that
// needs the coordination its caller holds.
const held = new AsyncLocalStorage();
const channels = new WeakMap();

const sleep = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });
const identity = (reply) => reply;

// True if `promise` settled within `ms`; never rejects.
function settlesWithin(promise, ms) {
  let timer;
  return Promise.race([
    promise.then(() => true, () => true),
    new Promise((resolve) => { timer = setTimeout(resolve, Math.max(0, ms), false); }),
  ]).finally(() => clearTimeout(timer));
}

/** The worker no longer retains the job's record: it was pruned once terminal. */
export function absent(err) {
  return err instanceof WorkerErrorResponse && err.code === 'job_expired';
}

/**
 * The worker denies having issued a job ID it admitted: its own authority is
 * contradicted, so nothing it reports about that job can be relied on and
 * only its confirmed exit settles the job.
 */
export function contradicted(err) {
  return err instanceof WorkerErrorResponse && err.code === 'unknown_job';
}

function notExecuted(jobId, err) {
  return new NativeJobError('not_executed', `Native job ${jobId} ended before it was authorized.`, { cause: err, jobId });
}

function outcomeUnavailable(jobId, err) {
  return new NativeJobError(
    'outcome_unavailable',
    `Native job ${jobId} settled, but the worker no longer retained its record; what it did is unknown.`,
    { cause: err, jobId },
  );
}

function invalidPage(detail) {
  return new NativeJobError('read_page_invalid', `A page of a retained result is not consistent: ${detail}.`);
}

// The records of a paged result with their continued strings joined
// (reads/snapshot.rs): a string too long for its record comes ahead of it in
// records of one string each, and its place holds how many. Only the strings
// of the record being completed are ever held.
function continuing(taker) {
  let parts = [];
  return {
    record(values) {
      if (typeof values[0] === 'string') {
        if (values.length !== 1) throw invalidPage('a continued string is not alone in its record');
        parts.push(values[0]);
        return;
      }
      if (parts.length > 0) {
        let taken = 0;
        values.forEach((value, index) => {
          if (!Array.isArray(value)) return;
          values[index] = parts.slice(taken, taken + value[0]).join('');
          taken += value[0];
        });
        if (taken !== parts.length) throw invalidPage('a continued string belongs to no record');
        parts = [];
      } else if (values.some(Array.isArray)) {
        throw invalidPage('a record continues a string that did not precede it');
      }
      taker.record(values);
    },
    end() {
      if (parts.length > 0) throw invalidPage('the result ends within a continued string');
    },
  };
}

function isHighSurrogate(code) {
  return code >= 0xd800 && code <= 0xdbff;
}

// The end of the page of `text` starting at `start`: as much as fits the
// page budget once JSON-encoded, never splitting a surrogate pair.
function pageEnd(text, start) {
  let end = Math.min(text.length, start + PAGE_DATA_BYTES);
  for (;;) {
    if (end < text.length && isHighSurrogate(text.charCodeAt(end - 1))) end -= 1;
    if (end <= start) end = Math.min(text.length, start + 2);
    const size = Buffer.byteLength(JSON.stringify(text.slice(start, end)), 'utf8');
    if (size <= PAGE_DATA_BYTES) return end;
    end = start + Math.max(1, Math.floor(((end - start) * PAGE_DATA_BYTES) / size));
  }
}

/**
 * The delivery channel of `worker`, shared by every client of that
 * connection: the worker requires increasing submission numbers across the
 * session, and owner tokens are the session's.
 *
 * @param {object} worker - a connection from `startNativeWorker` granted the
 *   job capability
 */
export function nativeJobChannel(worker) {
  let channel = channels.get(worker);
  if (!channel) {
    channel = createChannel(worker);
    channels.set(worker, channel);
  }
  return channel;
}

function busy(cause) {
  return new NativeJobError(
    'native_busy',
    'Native processing is busy; try again shortly.',
    cause === undefined ? {} : { cause },
  );
}

/** A temporary refusal of unaccepted work: nothing was admitted, and it may be asked again. */
export function overloaded(err) {
  return err instanceof NativeJobError && err.code === 'native_busy';
}

/** A request refused before anything of it was written: the worker never saw it. */
export function unsent(err) {
  return err?.sent === false;
}

function createChannel(worker) {
  let submission = 0;
  let retirement = null;
  let stopping = false;
  let shutdownReport = null;
  // The shutdown's deadline, on performance.now(), once one began.
  let closeDeadline = null;
  const reservations = new Set();
  const idleWaiters = new Set();
  // Admitted jobs followed by a delivery, by job ID, with their project.
  const following = new Map();
  let readsInFlight = 0;
  const sharesInFlight = { ordinary: 0, backup: 0, paged: 0 };
  const sharesWaiting = { ordinary: 0, backup: 0, paged: 0 };
  // Waiting reads, oldest first: `{ share, resolve }`.
  const readWaiters = [];
  // Owner tokens the worker issued to this channel: of admitted jobs (their
  // delivery owner, until released or no longer recorded) and of accepted
  // reads (until released or expired). With `owned`, `ownerReservations`
  // counts the submissions written whose acceptance is not yet known: each
  // may bind an owner, so together they never exceed
  // ACTIVE_OWNERS. A reservation whose submission may have been accepted
  // (its reply lost) stays counted: that session is retired.
  const owned = new Map();
  let ownerReservations = 0;
  const readOwners = new Map();
  // Results passed to this channel's ownership, by job ID, until acknowledged,
  // surrendered or found no longer recorded.
  const retained = new Map();
  // Reports this channel confirmed published, by job ID (`published`).
  const reports = new Map();
  const reportObservers = new Set();
  // Independent status queries: every one held from its creation until each
  // of its callers has consumed its answer, and those still waiting to be
  // written, which later callers of the same job share.
  const liveQueries = new Set();
  const joinable = new Map();
  let subscribers = 0;
  let consumers = 0;
  const peaks = {
    queries: 0, subscribers: 0, owned: 0, activeOwners: 0, readOwners: 0, retained: 0, consumers: 0,
  };
  const peak = (name, value) => { if (value > peaks[name]) peaks[name] = value; };

  function unavailable() {
    return new NativeJobError('native_unavailable', 'Native processing is unavailable; restart the server to use it again.');
  }

  // A request whose authorization could not be established, so nothing was
  // sent: a busy authority is temporary overload like any other; anything
  // else keeps its own error, marked unsent.
  function unauthorized(err) {
    if (err instanceof WorkerErrorResponse) {
      err.sent = false;
      return err;
    }
    if (err?.code === 'busy') {
      const refusal = busy(err);
      refusal.sent = false;
      return refusal;
    }
    if (err !== null && typeof err === 'object') {
      err.sent = false;
      return err;
    }
    const refusal = unavailable();
    refusal.sent = false;
    return refusal;
  }

  // A transport refusal of unsent work in this channel's terms.
  function translated(err) {
    if (err instanceof NativeWorkerError && err.sent === false) {
      if (err.code === 'busy') return busy(err);
      if (err.code === 'fenced') {
        const refusal = unavailable();
        refusal.sent = false;
        return refusal;
      }
    }
    return err;
  }

  // The owner token this channel holds for what the request names.
  function ownerOf(type, fields) {
    if (OWNED_JOB_REQUESTS.has(type)) return owned.get(fields?.job_id);
    if (OWNED_READ_REQUESTS.has(type)) return readOwners.get(fields?.read_id);
    return undefined;
  }

  // One active owner reserved for a submission about to be written, or null
  // when every one is held. `bind` makes it the owner the acceptance issued;
  // `release` ends it once the submission is known not accepted. Each acts
  // once.
  function reserveOwner() {
    if (owned.size + ownerReservations >= ACTIVE_OWNERS) return null;
    ownerReservations += 1;
    peak('activeOwners', owned.size + ownerReservations);
    let reserved = true;
    const end = () => {
      if (!reserved) return false;
      reserved = false;
      ownerReservations -= 1;
      return true;
    };
    return {
      bind(jobId, token) {
        if (!end()) return;
        owned.set(jobId, token);
        peak('owned', owned.size);
      },
      release: end,
    };
  }

  // Every active owner is held: nothing was written, and the submission may
  // be asked again once one ends.
  function ownersHeld() {
    const refusal = new NativeJobError('delivery_capacity', 'Every active delivery owner of this session is held.');
    refusal.sent = false;
    return refusal;
  }

  // Keeps the owner tokens a reply issues, passes on or ends.
  function observe(type, fields, reply, slot) {
    if (ADMISSIONS.has(type) && reply.owner !== undefined) {
      if (slot !== null) {
        slot.bind(reply.job_id, reply.owner);
      } else {
        // Only a stand-in connection answers without writing, and so without
        // consulting `beforeWrite`: the owner is still never lost.
        owned.set(reply.job_id, reply.owner);
        peak('owned', owned.size);
      }
    } else if (READ_REQUESTS.has(type) && reply.owner !== undefined) {
      readOwners.set(reply.read_id, reply.owner);
      peak('readOwners', readOwners.size);
    } else if (type === 'read_release') {
      readOwners.delete(fields.read_id);
    } else if (type === 'job_release' && owned.has(fields.job_id)) {
      // The release passed the delivery ownership on to the result the job
      // bears, or ended it with a terminal record that bears none.
      if (reply.owner !== undefined) {
        owned.delete(fields.job_id);
        adopt(fields.job_id, reply.owner);
      } else if (TERMINAL.has(reply.state)) {
        owned.delete(fields.job_id);
      }
    }
  }

  // A refusal that ended what an owner token named. A job record the worker
  // no longer has, or denies having issued, leaves its owner nothing to
  // deliver, whichever request about it learned so; the worker reclaims that
  // descriptor as stale.
  function forget(type, fields, err) {
    if (!(err instanceof WorkerErrorResponse)) return;
    if (OWNED_JOB_REQUESTS.has(type) && (err.code === 'job_expired' || err.code === 'unknown_job')) {
      owned.delete(fields.job_id);
    } else if (OWNED_READ_REQUESTS.has(type) && (err.code === 'read_expired' || err.code === 'unknown_read')) {
      readOwners.delete(fields.read_id);
    }
  }

  /**
   * Sends one request and resolves with what `consume` returns for its
   * reply, the reply charged until `consume` has finished. The owner token
   * this channel holds for the job or read it names is presented with it.
   */
  function request(type, fields = {}, consume = identity, { creation } = {}) {
    return send(type, fields, { owner: ownerOf(type, fields), consume, creation });
  }

  // A submission reserves its owner as its frame is about to be written, so
  // one still waiting to be written holds none, and is refused unsent when
  // every owner is held. A refusal by the worker admitted nothing and ends
  // the reservation; any other failure once written may follow an
  // acceptance, so the reservation stays.
  function send(type, fields, {
    owner, consume = identity, raw = false, onWrite, creation,
  } = {}) {
    // A protected request a web request caused is sent under its own
    // authorization (src/native/request-authority.js). Submissions are
    // authorized one after another in their sequence order, so the
    // authorization round trip never lets a later submission overtake an
    // earlier one; nothing else waits for anything. A keyed creation's
    // authority is resolved only for the authorizing `job_proceed` page.
    const action = authorityAction(type, fields, owner);
    if (creation !== undefined && action !== 'job_proceed') {
      return Promise.reject(new TypeError('Only an authorizing job_proceed page carries a keyed creation.'));
    }
    const authorize = action === null ? null : currentRequestAuthority();
    if (authorize !== null) {
      const target = authorityTarget(action, fields);
      const authorized = (queued) => {
        let reached = false;
        return authorize(action, target, (held) => {
          reached = true;
          return writeRequest(type, {
            ...fields, authority: held.authority, authority_owner: held.authority_owner,
          }, { owner, consume, raw, onWrite, queued });
        }, creation).catch((err) => {
          // Authorization that failed or was denied before the request was
          // handed over sent nothing, so it can never be taken for a lost
          // acceptance.
          if (reached) throw err;
          throw unauthorized(err);
        });
      };
      if (!ADMISSIONS.has(type)) return authorized(undefined);
      return submitInOrder(authorized);
    }
    // It has no authorization to wait for, but earlier submissions may, and
    // the worker refuses one that a later one overtook.
    if (type === NOTIFICATION_SUBMIT || type === SCAN_SUBMIT || OBSERVATIONS.has(type)) {
      return submitInOrder((queued) => writeRequest(type, fields, { owner, consume, raw, onWrite, queued }));
    }
    return writeRequest(type, fields, { owner, consume, raw, onWrite });
  }

  // Submissions under authority: each begins its authorization only once the
  // previous one's frame is queued for writing (or it ended without one), so
  // they reach the worker in sequence order.
  let submissionTurn = Promise.resolve();
  function submitInOrder(start) {
    let release;
    const turn = new Promise((resolve) => { release = resolve; });
    const previous = submissionTurn;
    submissionTurn = turn;
    const run = previous.then(() => start(release));
    run.then(() => release(), () => release());
    return run;
  }

  function writeRequest(type, fields, {
    owner, consume = identity, raw = false, onWrite, queued,
  } = {}) {
    let slot = null;
    const beforeWrite = ADMISSIONS.has(type)
      ? () => {
        slot = reserveOwner();
        return slot === null ? ownersHeld() : null;
      }
      : undefined;
    let sent;
    try {
      sent = worker.jobRequest(type, fields, {
        owner,
        raw,
        onWrite,
        beforeWrite,
        consume: (reply, ...rest) => {
          if (!raw) observe(type, fields, reply, slot);
          return consume(reply, ...rest);
        },
      });
      // Queued in sequence order: the next submission may be authorized.
      queued?.();
    } catch (err) {
      sent = Promise.reject(err);
    }
    return Promise.resolve(sent).then((value) => {
      // Accepted without an owner (a session without correlated exchanges).
      slot?.release();
      return value;
    }, (err) => {
      if (slot !== null && (err instanceof WorkerErrorResponse || unsent(err))) slot.release();
      forget(type, fields, err);
      throw translated(err);
    });
  }

  // A reply kept, charged to its decoding allowance, until `release()`.
  function hold(type, fields, options) {
    return new Promise((resolve, reject) => {
      request(type, fields, (reply) => new Promise((release) => { resolve({ reply, release }); }), options).catch(reject);
    });
  }

  /**
   * The worker's snapshot of job `jobId` for a caller that owns no delivery
   * of it (a status request), resolved with what `consume` returns for it.
   * Callers while one query of the job still waits to be written share it,
   * so its answer is never older than their call; the shared answer stays
   * charged until every caller sharing it has consumed it. Beyond its
   * callers' bound, the queries' bound or every caller's bound the query is
   * answered as busy before anything is sent.
   *
   * A query caused by a web request is sent under that request's own
   * authorization, so its answer, or its denial, belongs to that request
   * alone: it is never shared, in either direction, and takes an
   * independent query of its own within the same bounds.
   */
  function query(jobId, consume = identity) {
    const requestBound = currentRequestAuthority() !== null;
    let descriptor = requestBound ? undefined : joinable.get(jobId);
    if (subscribers >= MAX_SUBSCRIBERS) return Promise.reject(busy());
    if (descriptor && descriptor.waiters.length >= MAX_QUERY_SHARERS) return Promise.reject(busy());
    if (!descriptor) {
      if (liveQueries.size >= MAX_INDEPENDENT_QUERIES) return Promise.reject(busy());
      descriptor = { jobId, waiters: [] };
      liveQueries.add(descriptor);
      peak('queries', liveQueries.size);
      if (!requestBound) joinable.set(jobId, descriptor);
      const leave = () => { if (joinable.get(jobId) === descriptor) joinable.delete(jobId); };
      send('job_query', { job_id: jobId }, {
        onWrite: leave,
        consume: (reply) => answer(descriptor, { reply }),
      }).catch((err) => {
        leave();
        // A refusal for capacity is temporary overload of independent
        // status, answered as busy like any other.
        const refused = err instanceof WorkerErrorResponse && BUSY_REFUSALS.has(err.code);
        return answer(descriptor, { error: refused ? busy(err) : err });
      });
    }
    subscribers += 1;
    peak('subscribers', subscribers);
    return new Promise((resolve, reject) => { descriptor.waiters.push({ consume, resolve, reject }); });
  }

  // Every caller of a query consumes its answer; the query and each of its
  // callers stay counted until that caller has finished.
  async function answer(descriptor, outcome) {
    // Callers join only until the query is written; an answer or failure
    // proves it was, so nobody joins it from here on.
    if (joinable.get(descriptor.jobId) === descriptor) joinable.delete(descriptor.jobId);
    const { waiters } = descriptor;
    await Promise.all(waiters.map(async (waiter) => {
      try {
        if (outcome.error !== undefined) throw outcome.error;
        waiter.resolve(await waiter.consume(outcome.reply));
      } catch (err) {
        waiter.reject(err);
      } finally {
        subscribers -= 1;
      }
    }));
    liveQueries.delete(descriptor);
  }

  function readSlotFree(share) {
    return readsInFlight < READS_IN_FLIGHT && sharesInFlight[share] < READ_SHARES[share].inFlight;
  }

  function takeReadSlot(share) {
    readsInFlight += 1;
    sharesInFlight[share] += 1;
  }

  // A read slot, handed directly to the oldest waiter that may take it when
  // one is released.
  async function readSlot(share) {
    if (readSlotFree(share)) {
      takeReadSlot(share);
      return;
    }
    if (readWaiters.length >= MAX_READ_WAITERS || sharesWaiting[share] >= READ_SHARES[share].waiting) throw busy();
    sharesWaiting[share] += 1;
    await new Promise((resolve) => { readWaiters.push({ share, resolve }); });
  }

  function releaseReadSlot(share) {
    readsInFlight -= 1;
    sharesInFlight[share] -= 1;
    const next = readWaiters.findIndex((waiter) => readSlotFree(waiter.share));
    if (next === -1) return;
    const [waiter] = readWaiters.splice(next, 1);
    sharesWaiting[waiter.share] -= 1;
    takeReadSlot(waiter.share);
    waiter.resolve();
  }

  /**
   * A records-only read (`recovery_view`, `recovery_obligations`,
   * `backup_list` or `backup_inspect`): the
   * worker accepts it at once, its result is asked for until complete, then
   * released. Resolves with what `consume` returns for the result's fields,
   * the result charged until it has finished; a read the worker answered
   * with an error rejects with that WorkerErrorResponse, as a refusal of the
   * request itself would. A read establishes nothing, so a failure to
   * release it leaves only what the worker's retention expires.
   */
  function read(type, fields, { pollMs = 20, consume = identity } = {}) {
    const request_ = { ...fields, type };
    return served(BACKUP_READ_TYPES.has(type) || isOwnershipRead(type, fields) ? 'backup' : 'ordinary', type, fields, (readId) => (
      completion(readId, () => pollMs, (reply) => consume(readReadResult(reply.result, request_)))
    ));
  }

  /**
   * A read whose complete result the worker retains (a catalogue read): one
   * snapshot, taken page by page. `begin()` gives what takes it,
   * `{ record(values), end() }`: `record` is called with each record's values
   * in order, and the read resolves with what `end` returns once every one
   * was. Each page is charged to the decoding allowance only until its
   * records were taken, and the next is asked for only then, so a result of
   * any size is never held whole here. A result that expired before its last
   * page is read again from its beginning, with another `begin()`: records of
   * two results are never mixed, and none of a failed read is ever returned.
   *
   * What takes it may pass it on as it comes: `drained()` is awaited after
   * each page, which is charged no longer, before the next is asked for. A
   * read whose records were passed on is not read again: `repeatable` tells
   * whether none was. `signal` ends it at the next page, or the next look at
   * whether it is complete; it is released then as at every other end.
   */
  function readPaged(type, fields, begin, { repeatable = () => true, signal = null } = {}) {
    return served('paged', type, fields, (readId) => completion(
      readId,
      (polls) => {
        signal?.throwIfAborted();
        return PAGED_POLL_MS[Math.min(polls, PAGED_POLL_MS.length - 1)];
      },
      (reply) => readPagedResult(reply.result),
      (bytes) => takePages(readId, bytes, begin(), signal),
    ), repeatable);
  }

  // Every page of the retained result of `bytes` bytes, in order.
  async function takePages(readId, bytes, taker, signal) {
    const joined = continuing(taker);
    let offset = 0;
    while (offset < bytes) {
      signal?.throwIfAborted();
      offset = await request('read_page', { read_id: readId, offset }, ({ next, records }) => {
        if (next > bytes) throw invalidPage(`it ends at ${next} of ${bytes} bytes`);
        for (const record of records) joined.record(record);
        return next;
      });
      await taker.drained?.();
    }
    joined.end();
    return taker.end();
  }

  // A read of `share`, accepted, retrieved by `retrieve` and released.
  async function served(share, type, fields, retrieve, repeatable = () => true) {
    await readSlot(share);
    try {
      for (let attempt = 0; ; attempt += 1) {
        const readId = await accepted(() => request(type, fields, (reply) => reply.read_id));
        let outcome;
        try {
          outcome = await retrieve(readId);
        } catch (err) {
          // Its result was not retained until it was retrieved: ask again.
          if (err instanceof WorkerErrorResponse && err.code === 'read_expired' && attempt < READ_REACQUISITIONS && repeatable()) continue;
          throw err;
        }
        if (outcome.failed === undefined) return outcome.value;
        throw new WorkerErrorResponse({ code: outcome.failed.code, message: outcome.failed.message, id: null });
      }
    } finally {
      releaseReadSlot(share);
    }
  }

  // The accepted read `readId`, once complete or failed, consumed (and, with
  // `follow`, what `consume` returned followed once its reply is released),
  // then released. `pollMs` gives the wait after each query still pending.
  async function completion(readId, pollMs, consume, follow = identity) {
    try {
      for (let polls = 0; ; polls += 1) {
        const outcome = await request('read_query', { read_id: readId }, async (reply) => {
          if (reply.state === 'pending') return null;
          if (reply.state === 'completed') return { value: await consume(reply) };
          return { failed: { code: reply.error.code, message: reply.error.message } };
        });
        if (outcome?.failed !== undefined) return outcome;
        if (outcome !== null) return { value: await follow(outcome.value) };
        await sleep(pollMs(polls));
      }
    } finally {
      try {
        await request('read_release', { read_id: readId }, () => undefined);
      } catch {
        // Expired, or the connection failed: nothing of it is retained here.
      }
    }
  }

  // Sends new work until the worker accepts it, within the admission wait. A
  // refusal for capacity, the worker's or this channel's own when every
  // active owner is held, admitted nothing, so `send` may ask again; once the
  // wait ends, or the session stops admitting, the work is answered as busy
  // or unavailable, never as lost.
  async function accepted(sendWork) {
    const until = performance.now() + ADMISSION_WAIT_MS;
    for (;;) {
      try {
        return await sendWork();
      } catch (err) {
        const capacity = err instanceof WorkerErrorResponse || (err instanceof NativeJobError && unsent(err));
        if (!(capacity && CAPACITY_REFUSALS.has(err.code))) throw err;
        if (stopping || retirement !== null) throw unavailable();
        if (performance.now() + ADMISSION_RETRY_MS >= until) throw busy(err);
        await sleep(ADMISSION_RETRY_MS);
      }
    }
  }

  // Sends new work once; a refusal for capacity is answered as busy.
  async function asked(sendWork) {
    try {
      return await sendWork();
    } catch (err) {
      throw CAPACITY_REFUSALS.has(err?.code) ? busy(err) : err;
    }
  }

  function connected() {
    return retirement === null && worker.state === 'ready';
  }

  // Admits new deliveries: connected and not shutting down.
  function available() {
    return connected() && !stopping;
  }

  // Only the worker's exit proves that a job whose settlement can no longer
  // be observed is not still running. Termination is requested (or, after a
  // connection failure, already under way), escalating by the shutdown's
  // deadline if one began, and its exit awaited without a deadline: what
  // waits on it keeps its coordination until then.
  function retire() {
    retirement ??= (async () => {
      try {
        return await worker.close(closeDeadline === null ? undefined : { deadline: closeDeadline });
      } catch {
        return worker.exited;
      }
    })();
    return retirement;
  }

  function notifyIdle() {
    if (reservations.size > 0) return;
    for (const resolve of idleWaiters) resolve();
    idleWaiters.clear();
  }

  function idle() {
    if (reservations.size === 0) return Promise.resolve();
    return new Promise((resolve) => { idleWaiters.add(resolve); });
  }

  /** Accounts for one delivery from before its submission until it has finished. */
  function reserve(projectId) {
    if (!available()) throw unavailable();
    if (reservations.size >= MAX_DELIVERIES) throw busy();
    const reservation = Object.freeze({
      projectId,
      release() {
        const released = reservations.delete(reservation);
        if (released) notifyIdle();
        return released;
      },
    });
    reservations.add(reservation);
    return reservation;
  }

  /**
   * Submits `job` and resolves with its native job ID once admitted, its
   * delivery owner kept here. A refusal for capacity is asked again within
   * the admission wait, then answered as `native_busy`, as is a submission
   * that could not wait here; any other worker refusal rejects with its
   * WorkerErrorResponse. A lost reply retires the session and rejects as
   * `interrupted` once its exit is confirmed. Without a `job` it is work of
   * the application's own: `submit` names the `type` and `members` of its
   * submission, by default those of a notification operation, and `admitted`
   * what is taken of the answer.
   */
  async function admit(projectId, job, submit = {}) {
    const {
      type = job === null ? NOTIFICATION_SUBMIT : 'job_submit',
      members = job === null ? {} : { job },
      admitted = (reply) => reply.job_id,
    } = submit;
    if (held.getStore()?.has(projectId)) {
      throw new NativeJobError(
        'coordination_held',
        `A native job of project ${projectId} cannot be submitted while its coordination is held for another.`,
      );
    }
    if (!available()) throw unavailable();
    let number;
    try {
      return await accepted(() => {
        if (!available()) throw unavailable();
        submission += 1;
        number = submission;
        return request(type, { submission: number, ...members }, admitted);
      });
    } catch (err) {
      // Refused before it was sent, or by the worker: nothing was admitted.
      if (overloaded(err) || (err instanceof NativeJobError && err.code === 'native_unavailable')) throw err;
      if (err instanceof WorkerErrorResponse) throw err;
      if (unsent(err)) {
        if (err.code === 'invalid_request') {
          throw new NativeJobError('invalid_request', `Native job submission ${number} could not be sent: ${err.message}`, { cause: err });
        }
        throw unavailable();
      }
      await retire();
      throw new NativeJobError(
        'interrupted',
        `Native job submitted as ${number}, whose admission is unknown, did not report before the worker exited; what it did is unknown.`,
        { cause: err },
      );
    }
  }

  /**
   * Accepts one creation-ticket issuance (`creation_issue`,
   * `creation_prepare`, `creation_recover` or `creation_resume`; NAA-TKT-D01
   * to D06), or the closing of an operation (`creation_close`), under the calling web request's own authority, from this
   * session's submission sequence, then follows its job as its delivery owner
   * and resolves with its retained `creation_ticket` (or `creation_close`)
   * outcome once terminal.
   * Only the delivery owner reads it (an owner-presented `job_query`), and the
   * owner releases it once read (`job_release`); a release that fails leaves
   * the owner held here, accounted until the session ends, and is never sent
   * again. A refusal before acceptance rejects with the worker's refusal
   * (nothing was issued); a lost acceptance rejects as `interrupted` (what
   * was issued is unknown, and is never issued again here).
   *
   * An issuance is one delivery: it holds a delivery reservation from before
   * it enters the submission order until it has finished, so issuers beyond
   * the channel's delivery bound are answered busy at once, before anything
   * is queued or sent, and never accumulate ahead of the submission order.
   *
   * Once accepted, a failure to retrieve the issuance's outcome (a lost
   * answer, a closed channel, a record no longer kept) never shows that
   * nothing was issued: the row may already be committed. It rejects as
   * `interrupted`, retiring the session unless the worker answered that it
   * no longer keeps the record.
   */
  async function issue(type, { operationType, scope, issuance, operationId }) {
    if (!ISSUANCE_REQUESTS.has(type)) throw new TypeError(`${type} is not an issuance request`);
    return ownJob(type, {
      operation_type: operationType,
      scope,
      ...(issuance === undefined ? {} : { issuance }),
      ...(operationId === undefined ? {} : { operation_id: operationId }),
    }, (reply) => {
      const closing = type === 'creation_close' ? reply.result?.creation_close : null;
      if (closing) return structuredClone(closing);
      const summary = reply.result?.creation_ticket;
      return summary && typeof summary === 'object'
        ? { ...summary, standing: summary.standing ? { ...summary.standing } : null, counts: summary.counts ? { ...summary.counts } : null }
        : { disposition: reply.state === 'failed' ? 'failed' : 'outcome-unknown', failure: reply.failure ?? null };
    });
  }

  /**
   * A posting helper's change of its own Social Preparation session, under
   * the capability the calling web request presents, delivered like an
   * issuance: resolves with its retained `helper_change` outcome, or null
   * for a job that ended without one.
   */
  const changeForHelper = (fields) => ownJob(HELPER_CHANGE, fields, (reply) => {
    const told = reply.result?.[HELPER_CHANGE];
    return { outcome: told && typeof told === 'object' ? structuredClone(told) : null };
  }).then(({ outcome }) => outcome);

  /**
   * One operation of the application's own notification work, its
   * `specification` a text: resolves with its retained outcome `kind`, or null
   * for one that ended without. It has no authority behind it, whatever web
   * request it runs beside. `delivery` is `follow`'s; its `authorized` tells a
   * failure that did nothing from one that may have.
   */
  async function operate(delivery, kind, specification, pollMs) {
    const reservation = reserve(null);
    try {
      const jobId = await admit(null, null);
      return await follow(delivery, {
        projectId: null,
        jobId,
        projectOperationCoordinator: null,
        prepare: async () => ({ text: specification, paths: 0 }),
        proceed: NOTIFICATION_PROCEED,
        registration: null,
        pollMs,
        consume: (reply) => {
          const told = reply.result?.[kind];
          return told && typeof told === 'object' ? structuredClone(told) : null;
        },
      });
    } finally {
      reservation.release();
    }
  }

  /**
   * One observation of the application about itself (`observation_append` or
   * `observation_prune`): resolves with its retained outcome `kind`, or null
   * for a job that ended without one. It has no authority behind it, and it
   * never waits for room: what the worker or this channel has none for is
   * `native_busy` at once.
   */
  const recordObservation = (type, fields, kind) => ownJob(type, fields, (reply) => {
    const told = reply.result?.[kind];
    return { outcome: told && typeof told === 'object' ? { ...told } : null };
  }, { patient: false }).then(({ outcome }) => outcome);

  // One request whose acceptance admits its own job, followed to `outcomeOf`
  // its terminal reply. Unless `patient`, a refusal for want of room is final.
  async function ownJob(type, members, outcomeOf, { patient = true } = {}) {
    const reservation = reserve(null);
    try {
      return await ownJobReserved(type, members, outcomeOf, patient);
    } finally {
      reservation.release();
    }
  }

  async function ownJobReserved(type, members, outcomeOf, patient) {
    let number;
    let jobId;
    try {
      jobId = await (patient ? accepted : asked)(() => {
        if (!available()) throw unavailable();
        submission += 1;
        number = submission;
        return request(type, { ...members, submission: number }, (reply) => reply.job_id);
      });
    } catch (err) {
      if (overloaded(err) || (err instanceof NativeJobError && err.code === 'native_unavailable')) throw err;
      if (err instanceof WorkerErrorResponse) throw err;
      if (unsent(err)) throw unavailable();
      await retire();
      throw new NativeJobError(
        'interrupted',
        `"${type}" submitted as ${number}, whose acceptance is unknown, did not report before the worker exited.`,
        { cause: err },
      );
    }
    let outcome = null;
    try {
      for (let attempt = 0; outcome === null; attempt += 1) {
        // eslint-disable-next-line no-await-in-loop
        const { reply, release } = await hold('job_query', { job_id: jobId });
        try {
          if (TERMINAL.has(reply.state)) outcome = outcomeOf(reply);
        } finally {
          release();
        }
        // eslint-disable-next-line no-await-in-loop
        if (outcome === null) await new Promise((resolve) => { setTimeout(resolve, ISSUANCE_POLL_MS[Math.min(attempt, ISSUANCE_POLL_MS.length - 1)]); });
      }
    } catch (err) {
      const recordGone = err instanceof WorkerErrorResponse && (err.code === 'job_expired' || err.code === 'unknown_job');
      if (!recordGone && !unsent(err)) await retire();
      throw new NativeJobError(
        'interrupted',
        `"${type}" ${number} was accepted as job ${jobId}, but its outcome could not be retrieved; what it did is unknown.`,
        { cause: err },
      );
    }
    try {
      await request('job_release', { job_id: jobId });
    } catch {
      // The owner stays held here until the session ends; never sent again.
    }
    return outcome;
  }

  // Answers the job's registration wait with how the attempt ended. A stop
  // does not end the wait; only the end of the session does. A report the
  // worker no longer awaits is refused as `gate_unavailable`, and the round
  // settles from the receipt without it.
  async function register(jobId, gate, registration) {
    let attempt = 'failed';
    if (registration) {
      try {
        attempt = registration(gate);
      } catch {
        attempt = 'failed';
      }
    }
    try {
      await request('job_registration', {
        job_id: jobId, token: gate.token, operation_id: gate.operation_id, round: gate.round, attempt,
      }, () => undefined);
    } catch (err) {
      if (!(err instanceof WorkerErrorResponse && err.code === 'gate_unavailable')) throw err;
    }
  }

  // Follows the job until the worker reports it terminal, servicing every
  // registration round it presents meanwhile and handing `observe` each status
  // until then. Takes and returns a held reply.
  async function settle(jobId, current, { registration, pollMs, observe = undefined }) {
    let latest = current;
    try {
      for (;;) {
        if (TERMINAL.has(latest.reply.state)) {
          const terminal = latest;
          latest = null;
          return terminal;
        }
        observe?.(latest.reply);
        const { gate } = latest.reply;
        latest.release();
        latest = null;
        if (gate?.state === 'registration') await register(jobId, gate, registration);
        else await sleep(pollMs);
        latest = await hold('job_query', { job_id: jobId });
      }
    } finally {
      latest?.release();
    }
  }

  // Delivers `text` in ordered pages under the gate's `token`, the first
  // declaring its size and `paths`, the last authorizing execution. An empty
  // specification affecting no paths is authorized undeclared, as it
  // declares itself. A stop observed before a page withholds it; the worker
  // refuses a page once a stop was accepted. Returns the last reply held, or
  // the worker's refusal of a page or of the declaration.
  async function deliver(delivery, jobId, token, { text, paths, creation }, proceed, proceedWith) {
    const bytes = Buffer.byteLength(text, 'utf8');
    let index = 0;
    let offset = 0;
    for (;;) {
      if (delivery.cancelRequested || stopping) return { withheld: true };
      const end = text.length === 0 ? 0 : pageEnd(text, index);
      const data = text.slice(index, end);
      const last = end >= text.length;
      const fields = { ...proceedWith, job_id: jobId, token, offset };
      if (index === 0 && (bytes > 0 || paths > 0)) fields.specification = { bytes, paths };
      if (data !== '') fields.data = data;
      if (last) fields.proceed = true;
      // A keyed creation's authority goes with the authorizing page alone.
      const sent = last
        ? hold(proceed, fields, creation === undefined ? undefined : { creation })
        : request(proceed, fields, () => undefined);
      // Set with the request enqueued: a cancellation decided while it is in
      // flight follows the worker's answer, as the worker may still refuse it.
      if (last) delivery.authorizing = sent.then(() => true, () => false);
      let reply;
      try {
        reply = await sent;
      } catch (err) {
        if (err instanceof WorkerErrorResponse && err.code === 'gate_unavailable') return { withheld: true };
        if (err instanceof WorkerErrorResponse && PAGE_REFUSALS.has(err.code)) return { refused: err };
        // The authorizing page's own authority was denied or could not be
        // established: nothing was sent, so the job was not authorized.
        if (last && unsent(err)) return { refused: err };
        // The worker refused the authorizing page itself (its authority
        // revoked before acceptance, for one): a refused page changes
        // nothing, so the job was not authorized. A record no longer
        // retained, or denied, keeps its own handling.
        if (last && err instanceof WorkerErrorResponse && !absent(err) && !contradicted(err)) {
          return { refused: err };
        }
        throw err;
      }
      if (last) return { held: reply };
      offset += Buffer.byteLength(data, 'utf8');
      index = end;
    }
  }

  // Relays a running legacy body's progress under its executing gate
  // `token`: the latest update at most once at a time, in order. A failure to
  // report is kept for after the body has finished, never thrown into it.
  function progressReporter(jobId, token) {
    let last = null;
    let pending = null;
    let sending = null;
    let failure;
    // Started only with an update pending and no failure, so it always
    // yields before it ends and clears `sending` only after it was set.
    async function pump() {
      while (pending !== null && failure === undefined) {
        const progress = pending;
        pending = null;
        try {
          await request('job_report', { job_id: jobId, token, progress }, () => undefined);
        } catch (err) {
          failure = err;
        }
      }
      sending = null;
    }
    return {
      // `{ completed, total }`, validated by the caller. Completed work never
      // decreases: an update below the last is ignored and returns false.
      update({ completed, total }) {
        if (last !== null && completed < last.completed) return false;
        last = { completed, total };
        pending = last;
        if (sending === null && failure === undefined) sending = pump();
        return true;
      },
      async flush() {
        while (sending !== null) await sending;
        if (failure !== undefined) throw failure;
      },
    };
  }

  // Runs the legacy body `execute` once the worker reports the authorized
  // job executing at its gate, and reports its outcome; returns the
  // worker's last reply held. A job the worker stopped before then settles
  // without it. Once started, the body is awaited before anything else can fail.
  async function runLegacyBody(delivery, jobId, execute, pollMs) {
    let current = null;
    try {
      for (;;) {
        current = await hold('job_query', { job_id: jobId });
        if (TERMINAL.has(current.reply.state) || current.reply.gate?.state !== 'authorized') break;
        current.release();
        current = null;
        await sleep(pollMs);
      }
      if (current.reply.state !== 'running' || current.reply.gate?.state !== 'executing') {
        const last = current;
        current = null;
        return last;
      }
      const { token } = current.reply.gate;
      current.release();
      current = null;
      const progress = progressReporter(jobId, token);
      delivery.onStarted?.();
      try {
        delivery.outcome = { failed: false, value: await execute(progress.update) };
      } catch (error) {
        delivery.outcome = { failed: true, error };
      }
      await progress.flush();
      return await hold('job_report', {
        job_id: jobId, token, outcome: delivery.outcome.failed ? 'failed' : 'succeeded',
      });
    } finally {
      current?.release();
    }
  }

  // Ends the delivery's ownership of a terminal job's record; a result the
  // job bears passes to this channel's retained ownership, never dropped.
  async function releaseRecord(jobId) {
    try {
      await request('job_release', { job_id: jobId }, () => undefined);
    } catch (err) {
      if (!absent(err)) throw err;
    }
  }

  // Ends job `jobId`, which this delivery never authorized: `{ held }`, the
  // worker's reply held, or `{ accepted: true }` when the worker had accepted
  // its execution, which is then never stopped here. Its delivery owner
  // abandons it (`job_abandon`): settlement of its own unaccepted work,
  // needing no request authority, so revoked authority cannot leave it
  // holding its gate, grant and slot. Only a session without delivery
  // ownership stops it by `job_cancel`, under the request's own authority;
  // refused that, nothing else can end it, and only the session's governed
  // retirement does.
  async function endUnauthorized(jobId) {
    if (!owned.has(jobId)) {
      try {
        return { held: await hold('job_cancel', { job_id: jobId }) };
      } catch (err) {
        if (!unsent(err)) throw err;
        await retire();
        throw notExecuted(jobId, err);
      }
    }
    try {
      return { held: await hold('job_abandon', { job_id: jobId }) };
    } catch (err) {
      if (err instanceof WorkerErrorResponse && err.code === 'execution_accepted') return { accepted: true };
      throw err;
    }
  }

  // Inside the project's coordination: validates and delivers, or abandons
  // the job, runs its legacy body if it has one, then follows it to its
  // terminal state. Returns the terminal reply held.
  async function serveJob(delivery, jobId, { prepare, proceed, proceedWith, execute, registration, pollMs, observe }) {
    let current = await hold('job_query', { job_id: jobId });
    try {
      const first = current.reply;
      const waiting = first.state === 'running' && first.gate?.state === 'waiting' && !first.stop_requested;
      if (waiting && !delivery.cancelRequested && !stopping) {
        const { token } = first.gate;
        let specification;
        let refusal;
        try {
          specification = await prepare();
        } catch (err) {
          refusal = err;
        }
        if (refusal === undefined && !delivery.cancelRequested && !stopping) {
          const delivered = await deliver(delivery, jobId, token, specification, proceed, proceedWith);
          if (delivered.refused) refusal = delivered.refused;
          if (delivered.held) {
            delivery.authorized = true;
            delivery.onAuthorized?.();
            current.release();
            current = delivered.held;
            if (execute) {
              current.release();
              current = null;
              current = await runLegacyBody(delivery, jobId, execute, pollMs);
            }
          }
        }
        // A refusal is why the job did not run only if it came before any
        // cancellation; once one was requested, the stop decides instead.
        if (refusal !== undefined && !delivery.cancelRequested) delivery.refusal = refusal;
      }
      if (!delivery.authorized && !TERMINAL.has(current.reply.state)) {
        // Never authorized by this delivery: its owner abandons it, which
        // closes the gate and returns its grants without request authority,
        // so a revoked session cannot leave it holding them. The worker
        // decides under the lock that accepts the authorizing page: an
        // execution it accepted after all is refused abandonment and is
        // followed to its settlement as authorized work.
        const ending = await endUnauthorized(jobId);
        if (ending.accepted) {
          delivery.authorized = true;
          delivery.refusal = undefined;
          delivery.onAuthorized?.();
          if (execute) {
            current.release();
            current = null;
            current = await runLegacyBody(delivery, jobId, execute, pollMs);
          }
        } else {
          current.release();
          current = ending.held;
        }
      }
      const terminal = await settle(jobId, current, { registration, pollMs, observe });
      current = terminal;
      // The record's hold ends once the result was consumed with this reply;
      // a held record is never pruned, so one already gone held nothing. A
      // delivery owner ends with it, or passes to the result the job bears.
      if (delivery.release && (owned.has(jobId) || terminal.reply.result !== undefined)) await releaseRecord(jobId);
      delivery.result = retained.get(jobId) ?? null;
      current = null;
      return terminal;
    } finally {
      current?.release();
    }
  }

  // A record is pruned only once terminal. A gated job this delivery never
  // authorized never ran; one it authorized may have, with an outcome unknown here.
  async function serve(delivery, jobId, options) {
    try {
      return await serveJob(delivery, jobId, options);
    } catch (err) {
      if (!absent(err)) throw err;
      throw delivery.authorized ? outcomeUnavailable(jobId, err) : notExecuted(jobId, err);
    }
  }

  function interrupted(jobId, err) {
    return new NativeJobError(
      'interrupted',
      `Native job ${jobId} did not report a settlement before the worker exited; what it did is unknown.`,
      { cause: err, jobId },
    );
  }

  // Hands a held terminal reply to its consumer, then releases it.
  async function consumeHeld(terminal, consume) {
    try {
      return await consume(terminal.reply);
    } finally {
      terminal.release();
    }
  }

  /**
   * Follows an admitted job of a gated session through selection, the
   * project's coordination, delivery and settlement; resolves with what
   * `consume` returns for its terminal reply, which stays charged until
   * `consume` has finished. `delivery` carries the transient bookkeeping a
   * client shares with it: `cancelRequested`, set by the client once a
   * cancellation is requested, before it asks the worker to stop the job;
   * `authorizing` (null until the authorizing page is enqueued, then
   * resolving with whether the worker accepted it), `authorized` and
   * `refusal`, set here; `outcome` of a legacy body, set here; `result`, the
   * RetainedResult the released job bore, or null, set here; `release`,
   * `onAuthorized` and `onStarted`, read here.
   *
   * @param {object} delivery
   * @param {object} options
   * @param {number} options.projectId
   * @param {number} options.jobId
   * @param {object|null} options.projectOperationCoordinator - null for a job
   *   that takes no project coordination: one whose every effect its durable
   *   admission keeps apart, so it must neither wait for nor hold up the
   *   project's other work (a category deletion)
   * @param {() => Promise<{ text: string, paths: number }>} options.prepare -
   *   runs inside the coordination: validates the project, builds the
   *   specification from the current state and returns it as well-formed
   *   `text` with the number of `paths` it may affect, or throws a refusal
   * @param {(updateProgress: Function) => Promise<any>} [options.execute] -
   *   the legacy body of a legacy-body job, run inside the coordination once
   *   the worker reports the job executing; its outcome is kept as
   *   `delivery.outcome` (`{ failed, value | error }`) and `delivery.onStarted`
   *   is called as it starts
   * @param {string} [options.proceed] - the request type of its pages
   * @param {object} [options.proceedWith] - what each of them carries beside
   * @param {Function|null} options.registration
   * @param {number} options.pollMs
   * @param {(reply: object) => void} [options.observe] - handed each status of
   *   the job between its delivery and its end; it must not throw
   * @param {(reply: object) => any} [options.consume] - takes what its caller
   *   keeps of the terminal reply; the reply itself by default
   */
  async function follow(delivery, options) {
    following.set(options.jobId, options.projectId);
    try {
      const terminal = await followSelected(delivery, options);
      return await consumeHeld(terminal, options.consume ?? identity);
    } finally {
      following.delete(options.jobId);
    }
  }

  async function followSelected(delivery, {
    projectId, jobId, projectOperationCoordinator, prepare, proceed = 'job_proceed', proceedWith = {}, execute = null, registration, pollMs, observe,
  }) {
    let queued = null;
    try {
      // Queued: no Node.js coordination is held.
      for (;;) {
        queued = await hold('job_query', { job_id: jobId });
        if (queued.reply.state !== 'queued') break;
        queued.release();
        queued = null;
        await sleep(pollMs);
      }
    } catch (err) {
      queued?.release();
      // Pruned once terminal before this delivery authorized it: it never ran.
      if (absent(err)) throw notExecuted(jobId, err);
      await retire();
      throw interrupted(jobId, err);
    }
    if (TERMINAL.has(queued.reply.state)) {
      // Settled before it was ever selected (stopped or failed while queued):
      // it never ran, and its delivery owner ends here as for a served job.
      if (delivery.release && owned.has(jobId)) {
        try {
          await releaseRecord(jobId);
        } catch (err) {
          queued.release();
          await retire();
          throw interrupted(jobId, err);
        }
      }
      delivery.result = retained.get(jobId) ?? null;
      return queued;
    }
    queued.release();
    const serveSelected = async () => {
      try {
        return await serve(delivery, jobId, { prepare, proceed, proceedWith, execute, registration, pollMs, observe });
      } catch (err) {
        if (err instanceof NativeJobError) throw err;
        // Released only once the worker's exit is confirmed.
        await retire();
        throw interrupted(jobId, err);
      }
    };
    if (projectOperationCoordinator === null) return serveSelected();
    const holding = new Set([...(held.getStore() ?? []), projectId]);
    return projectOperationCoordinator.runAsync(projectId, () => held.run(holding, serveSelected));
  }

  /**
   * Follows an admitted job of an ungated session, inside the coordination
   * its caller took before submitting, until the worker reports it terminal;
   * resolves with what `consume` returns for its terminal reply.
   */
  async function followUngated(jobId, { registration, pollMs, projectId = null, consume = identity }) {
    following.set(jobId, projectId);
    let terminal;
    try {
      terminal = await settle(jobId, await hold('job_query', { job_id: jobId }), { registration, pollMs });
    } catch (err) {
      // A selected job runs at once here, so a pruned one may have run.
      if (absent(err)) throw outcomeUnavailable(jobId, err);
      await retire();
      throw interrupted(jobId, err);
    } finally {
      following.delete(jobId);
    }
    return consumeHeld(terminal, consume);
  }

  /**
   * Follows a result-bearing job by its compact status (`job_status`, never
   * a result's payload) until it is terminal and any result it bears is
   * sealed, then ends its delivery ownership with `job_release`, which
   * passes a borne result to this channel's retained ownership. Resolves
   * with `{ status, result }`: what `consume` returns for the last status,
   * and the RetainedResult, or null for a job that bears none.
   */
  async function followResult(jobId, { pollMs = 20, consume = identity } = {}) {
    if (!owned.has(jobId)) {
      throw new NativeJobError('owner_unavailable', `This channel holds no delivery owner of native job ${jobId}.`, { jobId });
    }
    following.set(jobId, null);
    try {
      let current = await hold('job_status', { job_id: jobId });
      try {
        while (!TERMINAL.has(current.reply.state) || current.reply.result?.state === 'pending') {
          current.release();
          current = null;
          await sleep(pollMs);
          current = await hold('job_status', { job_id: jobId });
        }
        await releaseRecord(jobId);
        const status = await consume(current.reply);
        return Object.freeze({ status, result: retained.get(jobId) ?? null });
      } finally {
        current?.release();
      }
    } catch (err) {
      if (err instanceof NativeJobError) throw err;
      if (absent(err)) throw outcomeUnavailable(jobId, err);
      if (err instanceof WorkerErrorResponse) throw err;
      await retire();
      throw interrupted(jobId, err);
    } finally {
      following.delete(jobId);
    }
  }

  // The result a release passed to this channel, held until acknowledged or
  // surrendered.
  function adopt(jobId, token) {
    const handle = retainedResult(jobId, token);
    retained.set(jobId, handle);
    peak('retained', retained.size);
  }

  function retainedResult(jobId, token) {
    const result = Object.freeze({ session: worker.session, job: String(jobId) });
    let disposition = 'retained';
    let consumption = null;
    let consuming = false;
    // The traversal the sink finished: a restart needs a finish of its own.
    let finished = null;
    // What is established about the result's report: null until asked,
    // `published` (with its summary) or `absent` once the worker confirmed
    // it, `uncertain` once a publication may have been received unanswered,
    // which only a later confirmation replaces.
    let report = null;

    // Publishes the result's report (`result_publish_report`) while the
    // result is still owned. The worker publishes once; asked again it
    // answers with the same summary, so a confirmation lost with its reply
    // is confirmed by asking again.
    async function publishReport() {
      try {
        const reply = await send('result_publish_report', { job_id: jobId, result }, { owner: owner() });
        report = Object.freeze({ state: 'published', summary: reply.summary });
        published(jobId, result, reply.summary);
      } catch (err) {
        if (err instanceof WorkerErrorResponse && err.code === 'report_absent') {
          report = Object.freeze({ state: 'absent' });
          return;
        }
        if (!(err instanceof WorkerErrorResponse) && !unsent(err)) report = Object.freeze({ state: 'uncertain' });
        throw err;
      }
    }

    function ended(how) {
      disposition = how;
      if (consumption !== null) {
        consumption = null;
        consumers -= 1;
      }
      retained.delete(jobId);
    }

    function owner() {
      if (disposition !== 'retained') {
        throw new NativeJobError('result_released', `The result of native job ${jobId} is ${disposition}.`, { jobId });
      }
      return token;
    }

    // The release of the result, and what the worker recorded. A reply lost
    // with the connection leaves the release's outcome unknown: it is never
    // sent again, and the result's ownership ends with the session.
    async function release(how) {
      let reply;
      try {
        reply = await send('result_release', { job_id: jobId, result, how }, { owner: owner() });
      } catch (err) {
        if (err instanceof WorkerErrorResponse) {
          // No record of it remains: nothing about its consumption is established.
          if (err.code === 'result_unknown') ended('unknown');
          throw err;
        }
        if (!unsent(err)) ended('uncertain');
        throw err;
      }
      ended(reply.how);
      return Object.freeze({ how: reply.how, repeated: reply.repeated, result });
    }

    return Object.freeze({
      jobId,
      result,
      /** `retained` until `acknowledged`, `surrendered`, `unknown` (no longer recorded) or `uncertain`. */
      get disposition() { return disposition; },
      /** Committed consumption: pages, facts and bytes, or null before any. */
      get progress() { return consumption?.progress ?? null; },
      /** The report's publication: null until asked, else `{ state, summary? }`. */
      get report() { return report; },

      /** The result's compact disposition as the worker observes it now. */
      status(consume = identity) {
        return send('job_status', { job_id: jobId }, { owner: owner(), consume });
      },

      /**
       * Consumes the result into `sink`, page by page, then calls its
       * explicit `finish` and, once that succeeded, acknowledges the result.
       * Resumes where an earlier call stopped (the sink failed or the call
       * was abandoned), never delivering a fact twice; with `restart` the
       * traversal starts over, even after a complete one, and the sink must
       * declare a replay-safe `restart`. A call without `restart` withdraws a
       * restart never sent, or refused by the worker, and is refused with
       * `restart_required` once one may have been sent, however later restart
       * attempts end. Resolves with the recorded release.
       */
      async consume(sink, { restart = false } = {}) {
        owner();
        if (consuming) throw new NativeJobError('result_consuming', `The result of native job ${jobId} is being consumed.`, { jobId });
        if (!sink || typeof sink.segment !== 'function' || typeof sink.page !== 'function' || typeof sink.finish !== 'function') {
          throw new TypeError('A result sink takes segment, page and finish.');
        }
        if (restart && typeof sink.restart !== 'function') {
          throw new ResultConsumptionError('restart_unsafe', 'the destination declares no replay-safe restart');
        }
        consuming = true;
        try {
          if (consumption === null) {
            if (consumers >= NODE_COMMUNICATION.consumers) {
              throw new NativeJobError('result_consumers', 'Every result consumer of the session is in use.', { jobId });
            }
            consumption = new ResultConsumption({ jobId, result });
            consumers += 1;
            peak('consumers', consumers);
          }
          if (restart) consumption.requestRestart();
          else consumption.withdrawRestart();
          while (consumption.needsPages) {
            const next = consumption.nextRequest();
            const current = consumption;
            const token = owner();
            const attempt = next.expect.restart && current.restartSent();
            try {
              await send('result_read', { job_id: jobId, result, ...next.fields }, {
                owner: token,
                raw: true,
                consume: ({ payload, id }) => current.accept(payload, id, next, sink),
              });
            } catch (err) {
              // Unwritten, or refused by the worker before its cursor moved:
              // that undoes this attempt only, never an earlier unknown one.
              if (attempt && (unsent(err) || err instanceof WorkerErrorResponse)) current.restartRefused(attempt);
              throw err;
            }
          }
          if (finished !== consumption.traversal) {
            await sink.finish(consumption.progress);
            finished = consumption.traversal;
          }
          // Acknowledged only once its report's publication is confirmed:
          // acknowledgement releases what the report is built from.
          if (report?.state !== 'published' && report?.state !== 'absent') await publishReport();
          return await release('acknowledged');
        } finally {
          consuming = false;
        }
      },

      /** Gives the result up unconsumed: explicit authority, never automatic. */
      surrender() {
        owner();
        if (consuming) throw new NativeJobError('result_consuming', `The result of native job ${jobId} is being consumed.`, { jobId });
        return release('surrendered');
      },
    });
  }

  // The reports this channel confirmed published, by job ID: what a report
  // request may name. The worker owns the reports and evicts them under its
  // own capacity; this index only remembers which results had one, and
  // which of those the worker no longer retains (`expired`), so an expired
  // report is told from one never published. It holds at most as many as
  // the worker retains results, the oldest forgotten first.
  function published(jobId, result, summary) {
    const record = Object.freeze({ jobId, result, summary, expired: false });
    reports.delete(jobId);
    reports.set(jobId, record);
    if (reports.size > REPORT_INDEX) reports.delete(reports.keys().next().value);
    notifyReport(record);
  }

  function expire(jobId, known = reports.get(jobId)) {
    if (!known || known.expired) return;
    const record = Object.freeze({ ...known, expired: true });
    if (reports.has(jobId)) reports.set(jobId, record);
    notifyReport(record);
  }

  // Whoever presents a job's status keeps its own record of the job's
  // report (`observeReports`), so a job it still presents never depends on
  // this bounded index to say whether its report was published or expired.
  function notifyReport(record) {
    for (const observer of reportObservers) {
      try {
        observer(record);
      } catch {
        // An observer's failure is its own; the index stays as it is.
      }
    }
  }

  // A report request for `jobId`'s published report, as `known` records it.
  async function reportRequest(type, jobId, fields, options = {}, known = reports.get(jobId)) {
    if (!known) {
      throw new NativeJobError('report_unknown', `No report of native job ${jobId} was published here.`, { jobId });
    }
    if (known.expired) {
      throw new NativeJobError('report_expired', `The report of native job ${jobId} is no longer retained.`, { jobId });
    }
    try {
      return await send(type, { job_id: jobId, result: known.result, ...fields }, options);
    } catch (err) {
      if (err instanceof WorkerErrorResponse && err.code === 'report_unknown') expire(jobId, known);
      throw err;
    }
  }

  // Every delivery still outstanding, as a shutdown reports it.
  function outstanding() {
    return Object.freeze({
      deliveries: reservations.size,
      jobs: Object.freeze([...following].map(([jobId, projectId]) => Object.freeze({ jobId, projectId }))),
      results: Object.freeze([...retained.keys()]),
    });
  }

  /**
   * Connected shutdown within one budget (`budgetMs`, from now): admission
   * closes, queued jobs are cancelled and running ones asked to stop, while
   * every delivery keeps servicing the registration rounds its job presents
   * until the job settles or the worker's deadline passes. Then the session
   * is retired and its exit awaited, escalating, until the shutdown's
   * deadline, which nothing extends; a later call returns the first one's
   * report. Resolves, never later than the deadline, with what it
   * established: `complete` only for a confirmed exit after a complete
   * retirement with no delivery outstanding; `exit`, or null while
   * `unconfirmed`; `incomplete` when the worker reported its retirement
   * incomplete; `answered`, whether the worker answered the shutdown, and its
   * `retirement` report if it did; what was still `outstanding` (results
   * still owned included, which end unacknowledged with the session); and
   * the worker's diagnostics whenever not complete.
   */
  function shutdown({ budgetMs = RETIREMENT_BUDGET_MS } = {}) {
    if (!Number.isSafeInteger(budgetMs) || budgetMs < 0) {
      return Promise.reject(new TypeError('budgetMs must be a non-negative integer number of milliseconds.'));
    }
    shutdownReport ??= retireWithin(budgetMs);
    return shutdownReport;
  }

  async function retireWithin(budgetMs) {
    // The deadline and the local fence come before anything is awaited.
    const deadline = performance.now() + budgetMs;
    closeDeadline = deadline;
    stopping = true;
    worker.fence?.();
    // The worker's own deadline leaves this side the time to end its process.
    const workerDeadline = deadline - (worker.terminationReserveMs ?? 0) - EXIT_MARGIN_MS;
    let report = null;
    let answered = false;
    if (retirement === null) {
      const budget = Math.max(0, Math.floor(workerDeadline - performance.now()));
      // Not awaited: retirement never waits for this exchange to be written
      // or answered. A failed connection is retired by the deliveries that
      // observe it.
      send('engine_shutdown', { budget_ms: budget }, {
        consume: (reply) => {
          answered = true;
          report = reply.retirement ?? null;
        },
      }).catch(() => {});
    }
    await settlesWithin(idle(), workerDeadline - performance.now());
    const remaining = outstanding();
    const exiting = retire();
    // `retire` never rejects; it resolves only with a confirmed exit.
    const exit = await settlesWithin(exiting, deadline - performance.now()) ? await exiting : null;
    const complete = exit !== null && exit.code === 0 && exit.signal === null && exit.lateExit !== true
      && remaining.deliveries === 0;
    return Object.freeze({
      complete,
      exit,
      unconfirmed: exit === null,
      incomplete: exit?.code === INCOMPLETE_RETIREMENT,
      answered,
      retirement: report,
      outstanding: remaining,
      diagnostics: complete ? null : (worker.diagnostics?.() ?? null),
    });
  }

  return {
    request,
    query,
    read,
    readPaged,
    reserve,
    admit,
    issue,
    changeForHelper,
    operate,
    recordObservation,
    follow,
    followUngated,
    followResult,
    /** The result of `jobId` this channel holds, until acknowledged or surrendered; else null. */
    retainedResult(jobId) {
      return retained.get(jobId) ?? null;
    },
    /**
     * The report this channel confirmed published for `jobId`
     * (`{ jobId, result, summary, expired }`), else null.
     */
    report(jobId) {
      return reports.get(jobId) ?? null;
    },
    /**
     * One page of `section` of `jobId`'s published report from `cursor`
     * (`{ position, offset }`, the section's start by default), as
     * `reportPageOf` takes it from the worker's frame: the section, its total,
     * the next cursor (null at its end), the summary, and `body`, the report
     * object's JSON as the worker wrote it, its items never decoded. `known`,
     * the caller's own record of the report, is used where this index no
     * longer holds it.
     */
    readReport(jobId, { section, cursor = null }, known = undefined) {
      const record = known ?? reports.get(jobId);
      return reportRequest('report_read', jobId, { section, ...(cursor === null ? {} : { cursor }) }, {
        raw: true,
        consume: ({ payload, id }) => reportPageOf(payload, { id, jobId, result: record?.result, section }),
      }, record);
    },
    /**
     * Lets the worker evict `jobId`'s report now; it refuses unless the
     * report's result was acknowledged and no page of it is being read.
     */
    async releaseReport(jobId, known = undefined) {
      const record = known ?? reports.get(jobId);
      const reply = await reportRequest('report_release', jobId, {}, {}, record);
      expire(jobId, record);
      return reply;
    },
    /** Calls `observer(record)` for every report published or found expired; returns its removal. */
    observeReports(observer) {
      if (typeof observer !== 'function') throw new TypeError('A report observer must be a function.');
      reportObservers.add(observer);
      return () => reportObservers.delete(observer);
    },
    retire,
    connected,
    available,
    /** True while any delivery is reserved, from before its submission until it has finished. */
    busy() {
      return reservations.size > 0;
    },
    idle,
    outstanding,
    shutdown,
    /** What the channel owns now and the most it owned at once, with its connection's. Observation only. */
    communication() {
      return Object.freeze({
        transport: worker.communication?.() ?? null,
        owned: owned.size,
        ownerReservations,
        readOwners: readOwners.size,
        retained: retained.size,
        consumers,
        queries: liveQueries.size,
        subscribers,
        reservations: reservations.size,
        readsInFlight,
        backupReadsInFlight: sharesInFlight.backup,
        pagedReadsInFlight: sharesInFlight.paged,
        readWaiters: readWaiters.length,
        peaks: Object.freeze({ ...peaks }),
      });
    },
  };
}
