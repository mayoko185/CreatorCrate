/**
 * The shared incremental consumer of complete typed results (D3-DEC05,
 * D3-DEC14, D3-DEC15; schema 1 of protocol/cursor.rs). A result arrives as
 * ordered pages, each one `result_page` frame of typed segments; this module
 * validates a page straight from its counted frame bytes and hands its facts,
 * one segment at a time, to an explicit server-owned destination (a sink). It
 * never decodes a page as a whole and never keeps a page, a text or a tree of
 * facts beyond the one segment being delivered: what a sink retains is the
 * sink's own.
 *
 * Page. The envelope is the exact layout the worker writes:
 * `{"type":"result_page","id":N,"job_id":N,"result":{"session":"D","job":"D"},
 * "schema":1,"sequence":"D","start":"P","segments":[...],"next":null|"P",
 * "complete":true|false}`, compact, with canonical decimals D and positions P
 * (eight dot-separated canonical decimals, a colon and a canonical offset).
 *
 * Segments. `[member, indices, kind, ...]`: `"o"` an object or a variant
 * begins (its variant name or null), `"z"` it ends; `"a"` a collection of a
 * count begins, `"y"` it ends; `"n"` null (also an absent optional
 * collection); `"b"` boolean; `"u"` and `"i"` canonical decimal strings at
 * full width; `"k"` a stable name; `"h"` a lowercase SHA-256; `"s"` a whole
 * text; `"t"` offset, total and one part of a longer text, offsets counted in
 * UTF-8 source bytes and never splitting a scalar.
 *
 * Validation. Every page is validated whole before any of its facts is
 * delivered: the envelope against what was asked for (exchange, job, exact
 * result identity, sequence, start), every segment's syntax, canonical
 * values, member order and types against the schema table below (which
 * mirrors the walkers of protocol/cursor.rs), collection counts, indices,
 * text continuation, and `next`/`complete` against where the result ended.
 * A page that fails changes nothing.
 *
 * Commitment. A page advances consumption only once the sink accepted each
 * of its segments and then the page boundary. If the sink fails part way, the
 * same page is asked for again (the worker repeats it exactly) and the
 * segments the sink already accepted are validated but not delivered again,
 * so no fact is duplicated. A restart from the first page needs a sink that
 * declares a replay-safe restart (`sink.restart`). Completion is the page
 * whose `complete` is true; acknowledging the result is the owner's step,
 * after the sink's explicit successful `finish` (src/native/job-delivery.js).
 *
 * Restart. A requested restart takes precedence over a completed traversal:
 * the result needs pages again until the restarted traversal completes. Once
 * a restart request was sent the worker's cursor may already have started
 * over (protocol/cursor.rs keeps no earlier position), so from then on the
 * traversal continues only by restarting; only a restart never sent, or
 * refused by the worker with its cursor unchanged, can be withdrawn.
 */
import { isCanonicalDecimal } from './worker-protocol.js';

export const RESULT_SCHEMA = 1;
/** The position of a result's first segment. */
export const BEGIN = '0.0.0.0.0.0.0.0:0';
const DEPTH = 8;
const U32_MAX = 4_294_967_295n;
const I64_MIN = -(2n ** 63n);
const I64_MAX = 2n ** 63n - 1n;
const HEX_DIGEST = /^[0-9a-f]{64}$/;
const SIGNED = /^-?(?:0|[1-9][0-9]*)$/;
const utf8 = new TextDecoder('utf-8', { fatal: true });

/** A page or a fact that breaks the result contract: consumption does not advance. */
export class ResultConsumptionError extends Error {
  constructor(code, message, { cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'ResultConsumptionError';
    this.code = code;
  }
}

const invalid = (reason) => new ResultConsumptionError('result_page_invalid', `invalid result page: ${reason}`);

// ---------------------------------------------------------------------
// Schema 1: every member of every type, in the worker's declaration order.

const KEYWORD = Object.freeze({ k: 'k' });
const TEXT = Object.freeze({ k: 's' });
const UNSIGNED = Object.freeze({ k: 'u' });
const SIGNED_INT = Object.freeze({ k: 'i' });
const BOOLEAN = Object.freeze({ k: 'b' });
const DIGEST = Object.freeze({ k: 'h' });
const optional = (of) => Object.freeze({ k: 'n', of });
const collection = (of) => Object.freeze({ k: 'a', of });
const members = (list) => Object.freeze(list.map(([name, type]) => Object.freeze({ name, type })));
const plain = (list) => Object.freeze({ k: 'o', variants: new Map([[null, members(list)]]) });
const variants = (map) => Object.freeze({
  k: 'o', variants: new Map(Object.entries(map).map(([name, list]) => [name, members(list)])),
});
const located = (member) => [['ordinal', UNSIGNED], [member, TEXT]];

const NEED = plain([['count', UNSIGNED], ['bytes', UNSIGNED]]);
const SHORTFALL = plain([['resource', KEYWORD], ['needed', NEED], ['held', NEED]]);
const ITEM_OUTCOME = plain([
  ['state', KEYWORD], ['stage_name', optional(TEXT)], ['stage_length', optional(UNSIGNED)],
  ['retained_slot', optional(TEXT)], ['retained_kind', optional(KEYWORD)], ['pending', BOOLEAN],
  ['detail', optional(TEXT)],
]);
const RECORDING = plain([
  ['disposition', variants({
    not_applied: [['failure', optional(KEYWORD)]], committed: [], uncertain: [], unauthorized: [],
  })],
  ['unresolved', KEYWORD], ['failure', optional(KEYWORD)], ['earlier', optional(KEYWORD)],
  ['uncertain', BOOLEAN], ['detail', TEXT],
]);
const OUTPUT = plain([
  ['path', TEXT], ['state', KEYWORD], ['size_bytes', UNSIGNED], ['sha256', optional(DIGEST)],
  ['reason', optional(KEYWORD)], ['detail', optional(TEXT)],
]);
const SETTLEMENT = variants({
  not_required: [],
  committed: [['reply', TEXT], ['replayed', BOOLEAN]],
  refused: [['reason', TEXT], ['replayed', BOOLEAN]],
  unconfirmed: [],
  unresolved: [['failure', optional(KEYWORD)], ['detail', TEXT]],
  uncertain: [['failure', optional(KEYWORD)], ['shared', BOOLEAN], ['detail', TEXT]],
  persistent: [['failure', optional(KEYWORD)], ['shared', BOOLEAN], ['detail', TEXT]],
  unauthorized: [['authority', KEYWORD], ['detail', TEXT]],
  contradicted: [['detail', TEXT]],
  ineligible: [['ineligible', variants({
    no_round: [], closed: [], removal: [], missing: [], wrong_kind: [['label', TEXT]],
  })]],
  unreserved: [['shortfall', SHORTFALL]],
});
const END = variants({
  settled: [['outcome', KEYWORD], ['replayed', BOOLEAN]],
  already_settled: [['outcome', optional(TEXT)]],
  unresolved: [],
  stopped: [],
  acted: [],
  unavailable: [['detail', TEXT]],
  withheld: [['detail', TEXT]],
  unreserved: [['shortfall', SHORTFALL]],
  not_issued: [['action', KEYWORD], ['refused', KEYWORD], ['recording', optional(RECORDING)]],
  plan_unrecorded: [['recording', RECORDING]],
  unrecorded: [
    ['action', KEYWORD], ['ordinal', optional(UNSIGNED)], ['outcome', optional(ITEM_OUTCOME)],
    ['directory', optional(KEYWORD)], ['recording', RECORDING],
  ],
});
const RECONCILIATION = plain([
  ['operation_id', TEXT], ['project_id', optional(SIGNED_INT)], ['root_label', TEXT], ['generation', TEXT],
  ['items', collection(plain([['ordinal', UNSIGNED], ['state', KEYWORD], ['paths', collection(TEXT)]]))],
  ['acceptance', BOOLEAN],
  ['accepted', collection(variants({
    kept_stage: located('stage'), unauthorized: located('path'), uncertain: located('path'),
    unreconciled: located('path'),
  }))],
]);
const CONDITION = variants({
  unavailable: [['detail', TEXT]],
  unadopted_directory: [],
  registration_due: [['request', plain([
    ['operation_id', TEXT], ['generation', TEXT], ['round', UNSIGNED], ['permit_token', TEXT],
  ])]],
  registration_refused: [['round', UNSIGNED]],
  registration_unresolved: [
    ['round', UNSIGNED], ['failure', KEYWORD], ['recoverable', BOOLEAN], ['uncertain', BOOLEAN], ['detail', TEXT],
  ],
  uncertain: located('path'),
  retained: located('path'),
  restoration_refused: [['ordinal', UNSIGNED], ['path', TEXT], ['error', TEXT]],
  kept_stage: located('path'),
  candidate_due: located('stage'),
  private_data_missing: [],
  other_generation: [['presence', variants({ present: [], absent: [], unobservable: [['detail', TEXT]] })]],
  residue: [['detail', TEXT]],
  refused: [['detail', TEXT]],
  reconciliation_due: [['request', RECONCILIATION]],
  acceptance_required: [],
  unauthorized: located('path'),
  archived: [],
  in_progress: [['job', UNSIGNED]],
  database_failure: [['failure', KEYWORD], ['recoverable', BOOLEAN], ['detail', TEXT]],
  deferred: [['detail', TEXT], ['never', BOOLEAN]],
});
const PAYLOAD = optional(variants({
  cleaned: [
    ['kind', KEYWORD], ['operation', TEXT], ['registration', SETTLEMENT], ['outputs', optional(collection(OUTPUT))],
    ['end', END], ['issued', UNSIGNED], ['replayed', UNSIGNED], ['conditions', collection(CONDITION)],
    ['more', UNSIGNED], ['observed', BOOLEAN], ['submitted', BOOLEAN],
    ['rounds', plain([['delivered', UNSIGNED], ['committed', UNSIGNED]])],
  ],
  interrupted: [
    ['kind', KEYWORD], ['operation', TEXT], ['outputs', collection(OUTPUT)], ['registered', optional(BOOLEAN)],
    ['refusal', optional(TEXT)], ['phase', optional(KEYWORD)], ['failure', optional(TEXT)],
    ['unrecorded', optional(plain([
      ['operation', TEXT], ['first', UNSIGNED], ['outcomes', collection(ITEM_OUTCOME)], ['recording', RECORDING],
    ]))],
  ],
}));
const ROOT = members([['state', KEYWORD], ['failure', optional(TEXT)], ['payload', PAYLOAD]]);

// ---------------------------------------------------------------------
// The schema state: where in the result the next segment belongs.

function initialState() {
  return { stack: [{ t: 'root', name: '', members: ROOT, at: 0 }], partial: null, done: false };
}

function copyState(state) {
  return {
    stack: state.stack.map((frame) => ({ ...frame })),
    partial: state.partial === null ? null : { ...state.partial },
    done: state.done,
  };
}

// The indices a segment of the current level names: each enclosing
// collection's current element, outermost first.
function currentIndices(stack, closing) {
  const indices = [];
  const last = closing ? stack.length - 1 : stack.length;
  for (let level = 0; level < last; level += 1) {
    if (stack[level].t === 'array') indices.push(stack[level].at);
  }
  return indices;
}

function sameIndices(a, b) {
  return a.length === b.length && a.every((value, at) => value === b[at]);
}

// One member of the current level is complete.
function advance(state) {
  const top = state.stack[state.stack.length - 1];
  top.at += 1;
  if (top.t === 'root' && top.at === top.members.length) state.done = true;
}

// Applies one parsed segment to `state`, or throws: the member, indices and
// kind it may have where the result stands, its value's type, the counts of
// collections, the continuation of texts.
function apply(state, segment) {
  const { member, indices, kind } = segment;
  if (state.done) throw invalid(`segment ${member} follows the end of the result`);
  if (state.partial !== null) {
    const partial = state.partial;
    if (kind !== 't' || member !== partial.member || !sameIndices(indices, partial.indices)
      || segment.total !== partial.total || segment.offset !== partial.offset) {
      throw invalid(`text ${partial.member} does not continue at byte ${partial.offset} of ${partial.total}`);
    }
    partial.offset += segment.bytes;
    if (partial.offset > partial.total) throw invalid(`text ${member} exceeds its total`);
    if (partial.offset === partial.total) {
      state.partial = null;
      advance(state);
    }
    return;
  }
  const top = state.stack[state.stack.length - 1];
  if (kind === 'z' || kind === 'y') {
    const closes = kind === 'z' ? 'object' : 'array';
    const complete = top.t === 'array' ? top.at === top.count : top.t === 'object' && top.at === top.members.length;
    if (top.t !== closes || !complete || member !== top.name) {
      throw invalid(`${kind} ${member} does not end the ${top.t} ${top.name} where it stands`);
    }
    if (!sameIndices(indices, currentIndices(state.stack, true))) throw invalid(`the indices of ${member} (${kind})`);
    state.stack.pop();
    advance(state);
    return;
  }
  let expected;
  let name;
  if (top.t === 'array') {
    if (top.at >= top.count) throw invalid(`${member} follows the last element of ${top.name}`);
    expected = top.of;
    name = top.name;
  } else {
    if (top.at >= top.members.length) throw invalid(`${member} follows the last member of ${top.name || 'the result'}`);
    ({ name, type: expected } = top.members[top.at]);
  }
  if (member !== name) throw invalid(`member ${member} where ${name} belongs`);
  if (!sameIndices(indices, currentIndices(state.stack, false))) throw invalid(`the indices of ${member} (${kind})`);
  if (expected.k === 'n') {
    if (kind === 'n') {
      advance(state);
      return;
    }
    expected = expected.of;
  }
  switch (expected.k) {
    case 'o': {
      if (kind !== 'o') break;
      const list = expected.variants.get(segment.value);
      if (list === undefined) throw invalid(`${member} is not a variant ${JSON.stringify(segment.value)}`);
      if (state.stack.length >= 4 * DEPTH) throw invalid(`${member} nests too deeply`);
      state.stack.push({ t: 'object', name: member, members: list, at: 0 });
      return;
    }
    case 'a': {
      if (kind !== 'a') break;
      const count = BigInt(segment.value);
      if (count > U32_MAX) throw invalid(`${member} counts more elements than a position addresses`);
      state.stack.push({ t: 'array', name: member, of: expected.of, count: Number(count), at: 0 });
      return;
    }
    case 's':
      if (kind === 's') {
        advance(state);
        return;
      }
      if (kind === 't') {
        if (segment.offset !== 0) throw invalid(`text ${member} begins at byte ${segment.offset}`);
        if (segment.bytes > segment.total) throw invalid(`text ${member} exceeds its total`);
        if (segment.bytes === segment.total) {
          advance(state);
          return;
        }
        state.partial = { member, indices, total: segment.total, offset: segment.bytes };
        return;
      }
      break;
    default:
      if (kind === expected.k) {
        advance(state);
        return;
      }
  }
  throw invalid(`${member} is a "${kind}" segment where its schema has "${expected.k}"`);
}

// ---------------------------------------------------------------------
// Bytes of the frame: a strict reader of the compact layout the worker writes.

const literal = (text) => Buffer.from(text, 'latin1');
const PAGE_TYPE = literal('{"type":"result_page","id":');
const PAGE_JOB = literal(',"job_id":');
const PAGE_SESSION = literal(',"result":{"session":"');
const PAGE_RESULT_JOB = literal('","job":"');
const PAGE_SCHEMA = literal('"},"schema":1,"sequence":"');
const PAGE_START = literal('","start":"');
const PAGE_SEGMENTS = literal('","segments":[');
const PAGE_NEXT = literal('],"next":');
const PAGE_COMPLETE = literal(',"complete":');

class Reader {
  constructor(bytes, at = 0) {
    this.bytes = bytes;
    this.at = at;
  }

  peek() {
    return this.bytes[this.at];
  }

  expect(expected) {
    if (this.at + expected.length > this.bytes.length || !this.bytes.subarray(this.at, this.at + expected.length).equals(expected)) {
      throw invalid(`expected ${JSON.stringify(expected.toString('latin1'))} at byte ${this.at}`);
    }
    this.at += expected.length;
  }

  byte(value) {
    if (this.bytes[this.at] !== value) throw invalid(`expected ${String.fromCharCode(value)} at byte ${this.at}`);
    this.at += 1;
  }

  // A JSON integer of digits only, as its source text.
  digits() {
    const start = this.at;
    while (this.at < this.bytes.length && this.bytes[this.at] >= 0x30 && this.bytes[this.at] <= 0x39) this.at += 1;
    if (this.at === start) throw invalid(`expected an integer at byte ${start}`);
    return this.bytes.toString('latin1', start, this.at);
  }

  // A JSON string: its decoded text and the UTF-8 bytes that text holds.
  string() {
    this.byte(0x22);
    const start = this.at;
    let escaped = false;
    for (;;) {
      if (this.at >= this.bytes.length) throw invalid('a string is not terminated');
      const byte = this.bytes[this.at];
      if (byte === 0x22) break;
      if (byte < 0x20) throw invalid('a string holds an unescaped control character');
      if (byte === 0x5c) {
        escaped = true;
        this.at += 2;
      } else {
        this.at += 1;
      }
    }
    const raw = this.bytes.subarray(start, this.at);
    this.at += 1;
    let text;
    try {
      text = escaped ? JSON.parse(`"${utf8.decode(raw)}"`) : utf8.decode(raw);
    } catch (err) {
      throw invalid(`a string is not valid UTF-8 JSON text: ${err.message}`);
    }
    if (!text.isWellFormed()) throw invalid('a string holds an unpaired surrogate');
    return { text, bytes: escaped ? Buffer.byteLength(text, 'utf8') : raw.length };
  }

  decimal() {
    const { text } = this.string();
    if (!isCanonicalDecimal(text)) throw invalid(`${JSON.stringify(text)} is not a canonical decimal`);
    return text;
  }

  position() {
    const { text } = this.string();
    if (!isPosition(text)) throw invalid(`${JSON.stringify(text)} is not a cursor position`);
    return text;
  }

  literalAt(text) {
    const bytes = literal(text);
    if (this.bytes.subarray(this.at, this.at + bytes.length).equals(bytes)) {
      this.at += bytes.length;
      return true;
    }
    return false;
  }
}

function isPosition(text) {
  const colon = text.indexOf(':');
  if (colon < 0) return false;
  const path = text.slice(0, colon).split('.');
  return path.length === DEPTH && path.every((part) => isCanonicalDecimal(part) && BigInt(part) <= U32_MAX)
    && isCanonicalDecimal(text.slice(colon + 1));
}

// One segment at the reader's position: its member, indices, kind and value.
function readSegment(reader) {
  reader.byte(0x5b);
  const member = reader.string().text;
  reader.byte(0x2c);
  reader.byte(0x5b);
  const indices = [];
  if (reader.peek() !== 0x5d) {
    for (;;) {
      const digits = reader.digits();
      if (digits.length > 1 && digits[0] === '0') throw invalid('an index is not canonical');
      const index = Number(digits);
      if (!(index <= Number(U32_MAX))) throw invalid('an index exceeds a position');
      indices.push(index);
      if (reader.peek() !== 0x2c) break;
      reader.at += 1;
    }
  }
  reader.byte(0x5d);
  reader.byte(0x2c);
  const kindText = reader.string().text;
  if (kindText.length !== 1) throw invalid(`kind ${JSON.stringify(kindText)}`);
  const kind = kindText;
  const segment = { member, indices, kind, value: null };
  const next = () => reader.byte(0x2c);
  switch (kind) {
    case 'z': case 'y': case 'n':
      break;
    case 'o':
      next();
      if (reader.literalAt('null')) segment.value = null;
      else segment.value = reader.string().text;
      break;
    case 'b':
      next();
      if (reader.literalAt('true')) segment.value = true;
      else if (reader.literalAt('false')) segment.value = false;
      else throw invalid(`${member} is not a boolean`);
      break;
    case 'u': case 'a':
      next();
      segment.value = reader.decimal();
      break;
    case 'i': {
      next();
      const { text } = reader.string();
      if (!SIGNED.test(text) || text === '-0' || BigInt(text) < I64_MIN || BigInt(text) > I64_MAX) {
        throw invalid(`${member} is not a canonical signed decimal`);
      }
      segment.value = text;
      break;
    }
    case 'k':
      next();
      segment.value = reader.string().text;
      if (segment.value === '') throw invalid(`${member} names an empty keyword`);
      break;
    case 'h':
      next();
      segment.value = reader.string().text;
      if (!HEX_DIGEST.test(segment.value)) throw invalid(`${member} is not a lowercase SHA-256`);
      break;
    case 's':
      next();
      segment.value = reader.string().text;
      break;
    case 't': {
      next();
      const offset = reader.decimal();
      next();
      const total = reader.decimal();
      next();
      const part = reader.string();
      if (part.text === '') throw invalid(`a part of ${member} makes no progress`);
      // Offsets count UTF-8 source bytes; texts this long stay exact as numbers.
      segment.offset = Number(offset);
      segment.total = Number(total);
      if (!Number.isSafeInteger(segment.total)) throw invalid(`text ${member} is longer than a frame stream holds`);
      segment.bytes = part.bytes;
      segment.value = Object.freeze({ offset, total, text: part.text });
      break;
    }
    default:
      throw invalid(`unknown segment kind ${JSON.stringify(kind)}`);
  }
  reader.byte(0x5d);
  return segment;
}

/**
 * The envelope of a page payload, checked against what the request asked
 * for (`expect`: `{ id, jobId, result: { session, job }, sequence, start }`),
 * with the byte offset where its segments begin.
 */
function readEnvelope(payload, expect) {
  const reader = new Reader(payload);
  reader.expect(PAGE_TYPE);
  if (reader.digits() !== String(expect.id)) throw invalid('the page answers another exchange');
  reader.expect(PAGE_JOB);
  if (reader.digits() !== String(expect.jobId)) throw invalid('the page names another job');
  reader.expect(PAGE_SESSION);
  const session = reader.digits();
  reader.expect(PAGE_RESULT_JOB);
  const job = reader.digits();
  reader.expect(PAGE_SCHEMA);
  if (session !== expect.result.session || job !== expect.result.job) throw invalid('the page names another result');
  const sequence = reader.digits();
  if (sequence.length > 1 && sequence[0] === '0') throw invalid('the sequence is not canonical');
  if (sequence !== String(expect.sequence)) throw invalid(`page ${sequence} where page ${expect.sequence} was asked for`);
  reader.expect(PAGE_START);
  // Positions hold only digits, dots and a colon.
  const startAt = reader.at;
  while (reader.at < payload.length && payload[reader.at] !== 0x22) reader.at += 1;
  const start = payload.toString('latin1', startAt, reader.at);
  if (!isPosition(start)) throw invalid('the start is not a cursor position');
  if (start !== expect.start) throw invalid(`the page starts at ${start}, not ${expect.start}`);
  reader.expect(PAGE_SEGMENTS);
  return { sequence, start, segmentsAt: reader.at };
}

// The tail after the segments: `next` and `complete`, consistent.
function readTail(reader) {
  reader.expect(PAGE_NEXT);
  const next = reader.literalAt('null') ? null : reader.position();
  reader.expect(PAGE_COMPLETE);
  let complete;
  if (reader.literalAt('true}')) complete = true;
  else if (reader.literalAt('false}')) complete = false;
  else throw invalid('complete is not a boolean ending the page');
  if (reader.at !== reader.bytes.length) throw invalid('the page continues after its envelope');
  if (complete !== (next === null)) throw invalid('next and complete disagree');
  return { next, complete };
}

// Validates a whole page against `state` (a copy, advanced) without
// delivering anything; returns its segment count and tail.
function validatePage(payload, segmentsAt, state) {
  const reader = new Reader(payload, segmentsAt);
  let segments = 0;
  if (reader.peek() !== 0x5d) {
    for (;;) {
      apply(state, readSegment(reader));
      segments += 1;
      if (reader.peek() !== 0x2c) break;
      reader.at += 1;
    }
  }
  if (segments === 0) throw invalid('a page makes no progress');
  const tail = readTail(reader);
  if (tail.complete !== (state.done && state.partial === null)) {
    throw invalid(tail.complete ? 'the page completes a result that has not ended' : 'the result ended on a page that is not complete');
  }
  return { segments, ...tail };
}

function fact(segment) {
  return Object.freeze({
    member: segment.member,
    indices: Object.freeze(segment.indices),
    kind: segment.kind,
    value: segment.value,
  });
}

/**
 * The consumption of one retained result: where it stands, between pages.
 * It holds no page and no fact; only positions, counts and the schema state
 * (a stack of at most a few dozen small frames), so it stays bounded however
 * large the result is.
 */
export class ResultConsumption {
  #jobId;
  #result;
  #state = initialState();
  // The next page to commit: its sequence and start, the worker's own count.
  #sequence = 0;
  #next = BEGIN;
  // Whether the worker has delivered a page of this traversal at all, and the
  // next forward sequence it will assign.
  #delivered = false;
  #workerSequence = 0;
  // A page delivered but not committed: its sequence, start and the
  // segments the sink accepted of it.
  #pending = null;
  // A restart asked for: null; 'requested', not sent, or refused with the
  // worker's cursor unchanged; 'sent', its page not yet received, so the
  // worker's cursor may have started over; 'delivered', the worker's cursor
  // started over but the sink has not restarted.
  #restart = null;
  #complete = false;
  // Restarts the sink accepted: a finish belongs to one traversal.
  #traversal = 0;
  #pages = 0;
  #facts = 0;
  #bytes = 0;

  constructor({ jobId, result }) {
    if (!Number.isSafeInteger(jobId) || jobId <= 0) throw new TypeError('jobId must be a positive integer');
    if (!isCanonicalDecimal(result?.session) || !isCanonicalDecimal(result?.job)) {
      throw new TypeError('result must be { session, job } canonical decimals');
    }
    this.#jobId = jobId;
    this.#result = Object.freeze({ session: result.session, job: result.job });
  }

  get result() { return this.#result; }
  /** Whether the current traversal completed; a pending restart starts another. */
  get complete() { return this.#complete; }
  /** Whether a page must still be read: a restart is pending or the traversal is incomplete. */
  get needsPages() { return this.#restart !== null || !this.#complete; }
  /** The traversal pages are delivered into: counts the restarts the sink accepted. */
  get traversal() { return this.#traversal; }
  /** Committed pages, facts and segment bytes. */
  get progress() {
    return Object.freeze({
      pages: this.#pages, facts: this.#facts, bytes: this.#bytes, sequence: this.#sequence, next: this.#next,
    });
  }

  /** Asks the next traversal to start over from the first page. */
  requestRestart() {
    this.#restart ??= 'requested';
  }

  /**
   * Withdraws a restart that cannot have reached the worker's cursor; one
   * that may have is refused with `restart_required`, changing nothing.
   */
  withdrawRestart() {
    if (this.#restart === 'requested') this.#restart = null;
    else if (this.#restart !== null) {
      throw new ResultConsumptionError('restart_required', 'a restart was sent: the traversal continues only by restarting the destination');
    }
  }

  /**
   * The restart request from nextRequest is about to be written. Returns
   * whether this attempt is the one that made the restart possibly sent: only
   * then can its own refusal undo that.
   */
  restartSent() {
    if (this.#restart !== 'requested') return false;
    this.#restart = 'sent';
    return true;
  }

  /**
   * The worker refused the restart request of an attempt with its cursor
   * unchanged, or it was never written. Only the attempt that made the
   * restart possibly sent (`attempt`, from restartSent) is undone: a later
   * attempt's refusal proves nothing about an earlier one whose outcome is
   * unknown, so that uncertainty stays.
   */
  restartRefused(attempt) {
    if (attempt === true && this.#restart === 'sent') this.#restart = 'requested';
  }

  /**
   * The fields of the next `result_read` beyond `job_id`, `result` and
   * `owner`, and what its page must carry.
   */
  nextRequest() {
    if (this.#restart !== null) {
      return { fields: { restart: true }, expect: { sequence: this.#workerSequence, start: BEGIN, restart: true } };
    }
    if (this.#complete) throw new ResultConsumptionError('result_complete', 'the result was consumed completely');
    if (this.#pending !== null) {
      return {
        fields: { start: this.#pending.start },
        expect: { sequence: this.#pending.sequence, start: this.#pending.start, restart: false },
      };
    }
    if (!this.#delivered) return { fields: {}, expect: { sequence: this.#workerSequence, start: BEGIN, restart: false } };
    return { fields: { start: this.#next }, expect: { sequence: this.#workerSequence, start: this.#next, restart: false } };
  }

  /**
   * Validates the page `payload` (its counted frame) answering exchange `id`
   * as asked by `request` (from nextRequest), then delivers its facts to
   * `sink` one at a time, each awaited, then its boundary, then commits.
   * Resolves with `{ complete }`. Throws ResultConsumptionError for an
   * invalid page (nothing delivered, nothing advanced) and rethrows a sink's
   * failure (what it accepted of the page is remembered, so a repeat skips it).
   */
  async accept(payload, id, request, sink) {
    const { expect } = request;
    const envelope = readEnvelope(payload, {
      id, jobId: this.#jobId, result: this.#result, sequence: expect.sequence, start: expect.start,
    });
    const repeat = !expect.restart && this.#pending !== null && this.#pending.sequence === expect.sequence;
    if (!repeat) {
      // A forward page the worker delivered: its cursor moved on.
      this.#delivered = true;
      this.#workerSequence = expect.sequence + 1;
    }
    if (expect.restart) {
      // The worker's cursor started over, whatever happens to this page.
      this.#restart = 'delivered';
      if (typeof sink.restart !== 'function') {
        throw new ResultConsumptionError('restart_unsafe', 'the destination declares no replay-safe restart');
      }
    }
    const tentative = expect.restart ? initialState() : copyState(this.#state);
    const checked = validatePage(payload, envelope.segmentsAt, tentative);
    if (expect.restart) {
      // Only a valid first page restarts the destination; then nothing of the
      // earlier traversal, its completion included, stands any longer.
      await sink.restart();
      this.#state = initialState();
      this.#restart = null;
      this.#complete = false;
      this.#pending = null;
      this.#next = BEGIN;
      this.#traversal += 1;
      this.#pages = 0;
      this.#facts = 0;
      this.#bytes = 0;
    }
    const skip = repeat ? this.#pending.accepted : 0;
    this.#pending = { sequence: expect.sequence, start: envelope.start, accepted: skip };
    const reader = new Reader(payload, envelope.segmentsAt);
    for (let index = 0; index < checked.segments; index += 1) {
      if (index > 0) reader.byte(0x2c);
      const segment = readSegment(reader);
      if (index < skip) continue;
      await sink.segment(fact(segment));
      this.#pending.accepted = index + 1;
    }
    await sink.page(Object.freeze({
      sequence: envelope.sequence, start: envelope.start, next: checked.next, complete: checked.complete,
      segments: checked.segments,
    }));
    this.#state = tentative;
    this.#pending = null;
    this.#pages += 1;
    this.#facts += checked.segments;
    this.#bytes += payload.length;
    this.#sequence = expect.sequence + 1;
    if (checked.complete) this.#complete = true;
    else this.#next = checked.next;
    return { complete: checked.complete };
  }
}
