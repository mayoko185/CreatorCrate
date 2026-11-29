/**
 * ID-03 — shared client controller for idempotent creation operations.
 *
 * One registry per window (never per DOM node) owns every logical creation
 * operation the page has started or recovered: its server identity (ticket,
 * operation id, type, scope), the immutable intent it dispatched, its
 * dispatch sequence and its latest authoritative outcome. Hosts (an app
 * dialog, a specialized JSON owner, a future multipart form) attach to a
 * named *session* and only supply their own fields, serialization, success
 * presentation and refresh. A host can be replaced (its DOM re-rendered or
 * swapped) without losing the operation: the next host attached to the same
 * session key is shown the same state.
 *
 * Ordering of a creation (see ARCHITECTURE.md, "Client creation controller
 * (ID-03)"):
 *   1. capture the intended submission (host.serialize) — nothing sent;
 *   2. obtain the ticket (POST /creation-operations) — no domain request;
 *   3. bind the ticket to that frozen intent and record minimal metadata;
 *   4. dispatch the domain request with `Idempotency-Key`.
 * Once dispatched, the operation is kept until an authoritative outcome
 * resolves it. Retries send the retained intent, never the current draft,
 * with a fresh CSRF token. A raw 5xx or a rejected fetch is never a failure:
 * it is "unconfirmed", and only /status, an exact retry or an atomic Close
 * resolves it. A payload mismatch never mints a replacement key.
 *
 * Browser persistence holds only the operation id, type, scope, host key and
 * dispatch time (no ticket, payload, CSRF token or draft). After a reload the
 * identity is recovered from the server (POST /creation-operations/recover),
 * which also works with storage unavailable through the owner-scoped
 * listing. Server ownership is always authoritative.
 *
 * ID-F2 — recovery by payload availability:
 *   A. the immutable original intent is still held (same page): Retry
 *      resends exactly it under the original deliver-capable ticket, bound
 *      or not; the current draft stays separate.
 *   B. the intent is gone but the server reports a bound fingerprint
 *      (`accepted`): re-entered values may be sent for *verification* under
 *      the verification-only recovery ticket; the server completes the
 *      original only on an exact fingerprint match, otherwise refuses
 *      without creating or changing anything. A mismatch never becomes the
 *      "original" and never mints a key.
 *   C. the intent is gone and nothing is bound yet: the original request may
 *      still arrive, so the current draft cannot claim the operation (the
 *      recovery ticket cannot bind, and the controller offers no such
 *      action). Check result and atomic Close only; after a confirmed Close
 *      the draft is an intentional new creation under a fresh key.
 * Several earlier unresolved operations for one form/scope are never merged
 * or silently attached: discovery adopts only an unambiguous one and offers
 * the rest for deliberate selection, paging the bounded server listing.
 */

export const CREATION_STATES = Object.freeze({
  EDITING: 'editing',
  OBTAINING_TICKET: 'obtaining-ticket',
  SENDING: 'sending',
  UNCONFIRMED: 'unconfirmed',
  CHECKING: 'checking-result',
  RETRYING: 'retrying-original',
  CLOSING: 'closing-original',
  CREATED: 'created',
  REJECTED: 'rejected',
  CLOSED: 'closed',
  PAYLOAD_MISMATCH: 'payload-mismatch',
  PROCESSING: 'processing',
  RECOVERY_REQUIRED: 'recovery-required',
  EXPIRED_UNUSED: 'expired-unused',
  DELETED_RESULT: 'deleted-result',
  REPLACED_TIMELINE: 'replaced-timeline',
});

const S = CREATION_STATES;
const BUSY = new Set([S.OBTAINING_TICKET, S.SENDING, S.CHECKING, S.RETRYING, S.CLOSING]);
const UNRESOLVED = new Set([S.UNCONFIRMED, S.PAYLOAD_MISMATCH, S.PROCESSING, S.RECOVERY_REQUIRED]);
// Final for this operation. Only these may replace a newer request's answer.
const TERMINAL = new Set([S.CREATED, S.REJECTED, S.CLOSED, S.EXPIRED_UNUSED, S.DELETED_RESULT, S.REPLACED_TIMELINE]);
// Terminal outcomes after which the current draft may become a *new*
// operation through the ordinary Create action (nothing was created).
const FRESH_ALLOWED = new Set([S.REJECTED, S.CLOSED, S.EXPIRED_UNUSED]);

/** Legal client transitions (from → allowed targets). */
export const CREATION_TRANSITIONS = Object.freeze({
  [S.EDITING]: [S.OBTAINING_TICKET, S.SENDING],
  [S.OBTAINING_TICKET]: [S.EDITING, S.SENDING],
  [S.SENDING]: [S.EDITING, S.UNCONFIRMED, ...TERMINAL, S.PAYLOAD_MISMATCH, S.PROCESSING, S.RECOVERY_REQUIRED],
  [S.UNCONFIRMED]: [S.CHECKING, S.RETRYING, S.CLOSING, ...TERMINAL],
  [S.PAYLOAD_MISMATCH]: [S.CHECKING, S.RETRYING, S.CLOSING, ...TERMINAL],
  [S.PROCESSING]: [S.CHECKING, S.CLOSING, ...TERMINAL],
  [S.RECOVERY_REQUIRED]: [S.CHECKING, S.RETRYING, S.CLOSING, ...TERMINAL],
  [S.CHECKING]: [...UNRESOLVED, ...TERMINAL],
  [S.RETRYING]: [...UNRESOLVED, ...TERMINAL],
  [S.CLOSING]: [...UNRESOLVED, ...TERMINAL],
  [S.CREATED]: [],
  [S.REJECTED]: [],
  [S.CLOSED]: [],
  [S.EXPIRED_UNUSED]: [],
  [S.DELETED_RESULT]: [],
  [S.REPLACED_TIMELINE]: [],
});

export const CREATION_PATHS = Object.freeze({
  issue: '/creation-operations',
  status: '/creation-operations/status',
  close: '/creation-operations/close',
  recover: '/creation-operations/recover',
  list: '/creation-operations',
  recovery: '/creation-operations/recovery',
});

export const CREATION_STORAGE_KEY = 'creatorcrate.creation-operations';
export const CREATION_STORAGE_VERSION = 1;
const STORAGE_MAX_ENTRIES = 25;
const STORAGE_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
const TRANSPORT_FIELDS = new Set(['_csrf', '_creationOperation']);
const OPERATION_ID = /^[0-9a-f]{32}$/;
const SAFE_TEXT = /^[a-z0-9][a-z0-9:._/-]{0,199}$/;
const SESSION_KEY = /^[A-Za-z0-9:._/-]{1,100}$/;

export const CREATION_MESSAGES = Object.freeze({
  unconfirmed: "We couldn't confirm whether your submission was completed. Your draft is still here.",
  changedDraft: 'You have newer unsaved changes. The original submission needs to be resolved separately.',
  notReceived: 'CreatorCrate has not received the original submission yet. It could still arrive, so retry it or cancel it before submitting again.',
  stillAccepted: 'CreatorCrate received the original submission but has not confirmed a result yet. Retry the original submission to complete it, or cancel it.',
  notCommitted: 'The original submission did not complete. Retrying it is safe.',
  missing: 'CreatorCrate has no record of the original submission yet. It may still arrive, so it was not treated as cancelled.',
  busy: 'CreatorCrate was busy. Nothing was changed; retry the original submission.',
  inputInvalid: 'CreatorCrate could not accept the submission as sent, so nothing was created. Cancel it before submitting a corrected draft.',
  inputRefused: 'The submission could not be accepted as sent. Nothing was created; correct it and submit again.',
  transportMissing: 'The latest retry could not be sent from this browser.',
  requestFailed: 'The latest request could not reach CreatorCrate.',
  // ID-F2: the original's values are gone (reload, another tab, native
  // navigation). Never claims what the server has or has not received.
  intentUnavailable: 'The original submission may still complete. Its submitted values are no longer available in this browser session.',
  verifyReentered: 'CreatorCrate recorded the values it received, so it can check values you re-enter. Only an exact match completes the original; anything else is refused without creating or changing anything.',
  unboundOptions: 'CreatorCrate has no record of its values yet, so re-entered values cannot be checked against it. Check its result, or cancel it so your current draft can be created separately.',
  unverified: 'CreatorCrate has not received the original submission yet, so your values were not checked or saved. Check its result, or cancel it so your current draft can be created separately.',
  verificationMismatch: 'The values you re-entered do not match the original submission. Nothing was created or changed, and your draft is still here.',
  candidatesOne: 'An earlier submission here was not confirmed. Review it to check its result or cancel it.',
  candidatesMany: 'Earlier submissions here were not confirmed. Each one is resolved separately: choose one to review it.',
  candidatesOther: 'Other earlier submissions here were not confirmed either. Each one is resolved separately.',
  // ID-Notes-F2: a Create refused beside offered unresolved operations.
  candidatesFenced: 'Resolve the earlier submission before creating another.',
  draftDiscarded: 'Your draft was discarded. The original submission still needs to be resolved.',
  created: 'The original submission was created.',
  createdChanged: 'The original submission was created. Your newer changes are still here and have not been saved.',
  createdRefreshFailed: 'Created, but this page could not refresh to show it.',
  rejected: 'The submission was refused. Correct it and submit again.',
  rejectedReplay: 'The submission was refused. Its original field messages are no longer available.',
  closed: 'The original submission was cancelled and will not run. You can submit your current draft as a new creation.',
  expired: 'The original creation key expired before it was used. Nothing was created; you can submit again.',
  deleted: 'The original submission created a record that has since been deleted. Nothing new was created.',
  replacedTimeline: "The database was restored after this submission, so its outcome can't be confirmed here. Check before creating it again.",
  historicalCreated: 'This submission was created before the database was restored. It cannot run again.',
  payloadMismatch: 'This submission was already sent with different content. Resolve the original submission before submitting again.',
  processing: 'The original submission is still being processed.',
  recoveryRequired: 'The original submission needs recovery before it can be cancelled.',
  unavailableOwner: "This submission can't be checked from this session.",
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  recoveredElsewhere: 'An earlier submission from this page was not confirmed.',
  // ID-Notes-F1 (N-F2): discovery that could not be completed is never an
  // empty answer, so nothing here claims there is no earlier submission.
  discoveryUnavailable: 'CreatorCrate could not check for earlier submissions here, so one may still complete. Nothing new is sent until they can be checked; your draft is still here.',
  discoveryPending: 'Checking for earlier submissions here before sending anything. Your draft is still here.',
  discoveryUnavailableOther: 'Other earlier submissions here could not be checked.',
  // WP04A-F3: the server's own issuance refused a new operation because an
  // earlier one of the same owner and target may still create.
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it, so nothing new was started. Your draft is still here; review the earlier submission first.',
  // WP04A-F3: the operation this rendered form was prepared for had already
  // been created. Its submitted values are not available here, so the form
  // is not compared with them.
  createdAssociated: 'This form was already submitted, and its Page was created. Its submitted values are not available here, so the values below were not compared with it and have not been saved. Nothing new is created unless you choose Create another.',
  // WP04A-F4: the form's own earlier submission (its ownership) is kept apart
  // from whichever earlier submission is being reviewed. These say so; none
  // claims what the unavailable original did or did not create.
  ownerUnavailable: 'The earlier submission associated with this form is no longer available. Review your draft before creating another. Nothing new is created from this form unless you choose Create another.',
  ownerHeld: "This form's own earlier submission still needs your decision. Nothing new is created from this form unless you choose Create another.",
  explicitChoice: 'Nothing new is created from this form unless you choose Create another.',
  otherCreated: 'The earlier submission you reviewed was created.',
  otherClosed: 'The earlier submission you reviewed was cancelled and will not run.',
  otherExpired: 'The earlier submission you reviewed expired before it was used. Nothing was created from it.',
  otherRejected: 'The earlier submission you reviewed was refused. Nothing was created from it.',
  otherDeleted: 'The earlier submission you reviewed created a record that has since been deleted.',
});

/**
 * ID-Notes-F1 (N-F2) — the states of a session's recovery discovery. Only
 * `complete` establishes that this owner has no unresolved operation of the
 * session's type and scope; `unresolved` means discovery finished and found
 * one (adopted, offered, or beyond the listing page read).
 */
export const CREATION_DISCOVERY_STATES = Object.freeze({
  NOT_PERFORMED: 'not-performed',
  PENDING: 'pending',
  COMPLETE: 'complete',
  UNAVAILABLE: 'unavailable',
  UNRESOLVED: 'unresolved',
});
const D = CREATION_DISCOVERY_STATES;

// A discovery read that did not produce an authoritative answer.
class CreationDiscoveryUnavailable extends Error {}

// ── Intent ──────────────────────────────────────────────────────────────

function isBlob(value) {
  return typeof Blob !== 'undefined' ? value instanceof Blob : (value && typeof value === 'object' && typeof value.arrayBuffer === 'function');
}

/**
 * An immutable submitted intent. `encoding` is 'urlencoded', 'multipart' or
 * 'json'. Form encodings keep ordered `[name, value]` entries (repeated names
 * kept in order, explicit empty strings kept, File/Blob values kept by
 * reference); JSON keeps the exact serialized body string. Transport fields
 * (`_csrf`, `_creationOperation`) are never part of an intent.
 */
export function createCreationIntent({ action, method = 'POST', encoding = 'urlencoded', entries = null, json = null } = {}) {
  if (typeof action !== 'string' || action.length === 0) throw new TypeError('Creation intent requires an action.');
  if (!['urlencoded', 'multipart', 'json'].includes(encoding)) throw new TypeError('Creation intent encoding is invalid.');
  const upper = String(method).toUpperCase();
  if (encoding === 'json') {
    if (typeof json !== 'string') throw new TypeError('A JSON creation intent requires its exact body string.');
    return Object.freeze({ action, method: upper, encoding, entries: null, json });
  }
  if (!Array.isArray(entries)) throw new TypeError('A form creation intent requires entries.');
  const frozen = entries
    .filter(([name]) => !TRANSPORT_FIELDS.has(name))
    .map(([name, value]) => {
      if (typeof name !== 'string') throw new TypeError('Creation intent field names must be strings.');
      if (typeof value !== 'string' && !isBlob(value)) throw new TypeError('Creation intent values must be strings or files.');
      if (encoding === 'urlencoded' && typeof value !== 'string') throw new TypeError('URL-encoded intents cannot carry files.');
      return Object.freeze([name, value]);
    });
  return Object.freeze({ action, method: upper, encoding, entries: Object.freeze(frozen), json: null });
}

/**
 * Capture a form's current submission as an intent (FormData order, which is
 * tree order; repeated and empty fields kept). `prepare(formData)` lets a host
 * shape this request's own entries, as app-dialogs' prepareRequestData does.
 */
export function captureFormIntent(form, { FormData: FormDataCtor = globalThis.FormData, prepare = null, encoding = null } = {}) {
  const formData = new FormDataCtor(form);
  prepare?.(formData);
  const declared = encoding || (form.enctype === 'multipart/form-data' || form.getAttribute?.('enctype') === 'multipart/form-data'
    ? 'multipart' : 'urlencoded');
  const entries = [];
  formData.forEach((value, name) => { entries.push([name, value]); });
  const action = form.getAttribute?.('action') || form.action;
  const method = form.getAttribute?.('method') || form.method || 'POST';
  return createCreationIntent({ action, method, encoding: declared, entries });
}

/** Exact equality: same target, encoding, entry order, strings and file identity. */
export function creationIntentsEqual(a, b) {
  if (!a || !b) return false;
  if (a.action !== b.action || a.method !== b.method || a.encoding !== b.encoding) return false;
  if (a.encoding === 'json') return a.json === b.json;
  if (a.entries.length !== b.entries.length) return false;
  return a.entries.every(([name, value], index) => name === b.entries[index][0] && value === b.entries[index][1]);
}

/** A fresh request body for one delivery; the retained intent is never mutated. */
export function creationRequestBody(intent, windowObject = globalThis) {
  if (intent.encoding === 'json') return { body: intent.json, contentType: 'application/json' };
  if (intent.encoding === 'multipart') {
    const formData = new windowObject.FormData();
    intent.entries.forEach(([name, value]) => formData.append(name, value));
    return { body: formData, contentType: null };
  }
  const params = new windowObject.URLSearchParams();
  intent.entries.forEach(([name, value]) => params.append(name, value));
  return { body: params, contentType: null };
}

// ── Persistence (minimal metadata only) ─────────────────────────────────

function validStoredEntry(entry) {
  return entry && typeof entry === 'object'
    && typeof entry.id === 'string' && OPERATION_ID.test(entry.id)
    && typeof entry.t === 'string' && SAFE_TEXT.test(entry.t)
    && typeof entry.s === 'string' && SAFE_TEXT.test(entry.s)
    && (entry.k === undefined || (typeof entry.k === 'string' && SESSION_KEY.test(entry.k)))
    && Number.isSafeInteger(entry.d) && entry.d > 0
    && (entry.st === 'issued' || entry.st === 'dispatched');
}

/**
 * Versioned, privacy-minimal recovery metadata in localStorage. Every access
 * is guarded: unavailable storage, quota errors, invalid JSON and corrupted
 * entries degrade to "nothing stored" and never block creation.
 */
export function createCreationPersistence(windowObject = globalThis, { now = () => Date.now() } = {}) {
  let storage = null;
  try {
    storage = windowObject.localStorage ?? null;
  } catch {
    storage = null;
  }
  function read() {
    if (!storage) return [];
    let raw;
    try {
      raw = storage.getItem(CREATION_STORAGE_KEY);
    } catch {
      return [];
    }
    if (typeof raw !== 'string') return [];
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return [];
    }
    if (!parsed || parsed.v !== CREATION_STORAGE_VERSION || !Array.isArray(parsed.ops)) return [];
    const cutoff = now() - STORAGE_MAX_AGE_MS;
    const seen = new Set();
    return parsed.ops.filter((entry) => {
      if (!validStoredEntry(entry) || entry.d < cutoff || seen.has(entry.id)) return false;
      seen.add(entry.id);
      return true;
    }).slice(-STORAGE_MAX_ENTRIES);
  }
  function write(ops) {
    if (!storage) return false;
    try {
      if (ops.length === 0) storage.removeItem(CREATION_STORAGE_KEY);
      else storage.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: CREATION_STORAGE_VERSION, ops: ops.slice(-STORAGE_MAX_ENTRIES) }));
      return true;
    } catch {
      return false;
    }
  }
  return Object.freeze({
    get available() { return storage !== null; },
    list: read,
    put({ operationId, operationType, scope, sessionKey = null, dispatchedAt, lifecycle }) {
      const entry = { id: operationId, t: operationType, s: scope, d: dispatchedAt, st: lifecycle };
      if (sessionKey && SESSION_KEY.test(sessionKey)) entry.k = sessionKey;
      if (!validStoredEntry(entry)) return false;
      // Re-read every time: another tab may have written since.
      return write([...read().filter((item) => item.id !== operationId), entry]);
    },
    remove(operationId) {
      const ops = read();
      if (!ops.some((item) => item.id === operationId)) return true;
      return write(ops.filter((item) => item.id !== operationId));
    },
  });
}

// ── Server outcome model ────────────────────────────────────────────────

function locationOf(result) {
  const location = result?.location;
  return typeof location === 'string' && /^\/(?![/\\])/.test(location) ? location : null;
}

/**
 * Map an authoritative server disposition (delivery, status, Close or
 * recover) onto a client state. Returns null when the answer carries no
 * typed disposition (a raw 5xx, a proxy page, malformed JSON): that is never
 * a terminal outcome.
 */
export function classifyCreationDisposition(creation, { purpose = 'deliver' } = {}) {
  if (!creation || typeof creation.disposition !== 'string') return null;
  const result = creation.result ?? null;
  switch (creation.disposition) {
    case 'committed':
      if (result?.state === 'deleted') return { state: S.DELETED_RESULT, result, replayed: creation.replayed === true };
      return { state: S.CREATED, result, replayed: creation.replayed === true, location: locationOf(result) };
    case 'rejected':
      return {
        state: S.REJECTED, outcomeCode: creation.outcomeCode ?? null, message: creation.message ?? null,
        fields: creation.fields && typeof creation.fields === 'object' ? creation.fields : null,
        fieldsRetained: creation.fieldsRetained !== false && creation.replayed !== true && creation.fields !== null,
        replayed: creation.replayed === true,
      };
    case 'closed': return { state: S.CLOSED };
    case 'expired': return { state: S.EXPIRED_UNUSED };
    case 'payload-mismatch': return { state: S.PAYLOAD_MISMATCH, bound: true };
    case 'historical':
      if (creation.state === 'committed') {
        if (result?.state === 'deleted') return { state: S.DELETED_RESULT, result, historical: true };
        return { state: S.CREATED, result, historical: true, location: locationOf(result) };
      }
      if (creation.state === 'rejected' || creation.state === 'closed') {
        return { state: creation.state === 'rejected' ? S.REJECTED : S.CLOSED, historical: true, fields: null, fieldsRetained: false };
      }
      return { state: S.REPLACED_TIMELINE, historical: true };
    case 'replaced-timeline': return { state: S.REPLACED_TIMELINE };
    case 'processing': return { state: S.PROCESSING };
    case 'recovery-required': return { state: S.RECOVERY_REQUIRED };
    // ID-F2: `bound` records what the answer proves about the payload
    // identity (monotonic: once bound, always bound).
    case 'issued': return { state: S.UNCONFIRMED, note: 'notReceived', bound: false };
    case 'accepted': return { state: S.UNCONFIRMED, note: 'stillAccepted', bound: true };
    case 'execution-failed': return { state: S.UNCONFIRMED, note: 'notCommitted', bound: true };
    case 'unverified': return { state: S.UNCONFIRMED, note: 'unverified', bound: false };
    // ID-05: the server refused this delivery before admission (a missing
    // Project Create Note location, say). Nothing was admitted or bound, but
    // the issued operation is not thereby abandoned: it stays unresolved here
    // until an atomic Close fences it (the session does that at once).
    case 'input-invalid':
      return {
        state: S.UNCONFIRMED, note: 'inputInvalid', inputInvalid: true, bound: false,
        message: typeof creation.message === 'string' ? creation.message : null,
        fields: purpose === 'deliver' && creation.fields && typeof creation.fields === 'object' ? creation.fields : null,
      };
    case 'contention': return { state: S.UNCONFIRMED, note: 'busy' };
    case 'missing': return { state: S.UNCONFIRMED, note: 'missing' };
    case 'not-found':
    case 'no-owner':
    case 'ticket-invalid':
    case 'ticket-mismatch':
      // The identity can no longer be checked from here: keep it, never
      // treat it as a fresh opportunity.
      return { state: S.RECOVERY_REQUIRED, note: 'unavailableOwner' };
    default:
      return purpose === 'deliver' ? { state: S.UNCONFIRMED } : null;
  }
}

async function readJson(response) {
  if (typeof response?.json !== 'function') return null;
  try {
    return await response.json();
  } catch {
    return null;
  }
}

// ── Registry, operations and sessions ───────────────────────────────────

const REGISTRY_PROPERTY = '__creatorCrateCreationOperations';

/** The window's one registry (created on first use). */
export function creationOperationRegistry(windowObject = globalThis, options = {}) {
  if (!windowObject[REGISTRY_PROPERTY]) {
    Object.defineProperty(windowObject, REGISTRY_PROPERTY, {
      value: createCreationOperationRegistry(windowObject, options), configurable: true, enumerable: false, writable: false,
    });
  }
  return windowObject[REGISTRY_PROPERTY];
}

/**
 * @param {Window} windowObject - supplies fetch, FormData, URLSearchParams
 *   and localStorage at the time of each use (a missing fetch is detected per
 *   request, never cached)
 */
export function createCreationOperationRegistry(windowObject = globalThis, { persistence = null, now = () => Date.now() } = {}) {
  const store = persistence ?? createCreationPersistence(windowObject, { now });
  const operations = new Map();
  const sessions = new Map();
  let localSequence = 0;

  function fetchOf() {
    return typeof windowObject.fetch === 'function' ? windowObject.fetch.bind(windowObject) : null;
  }

  // One HTTP exchange. Distinguishes "never sent" from "sent, outcome unknown".
  async function exchange(url, init) {
    const fetchFn = fetchOf();
    if (!fetchFn) return { dispatched: false, missingTransport: true };
    let pending;
    try {
      pending = fetchFn(url, { credentials: 'same-origin', redirect: 'follow', cache: 'no-store', ...init });
    } catch (error) {
      return { dispatched: false, error };
    }
    try {
      const response = await pending;
      return { dispatched: true, response, payload: await readJson(response) };
    } catch (error) {
      return { dispatched: true, error };
    }
  }

  function remember(op) {
    if (!op.operationId) return;
    store.put({
      operationId: op.operationId, operationType: op.operationType, scope: op.scope,
      sessionKey: op.sessionKey, dispatchedAt: op.dispatchedAt ?? op.issuedAt ?? now(),
      lifecycle: op.dispatches > 0 ? 'dispatched' : 'issued',
    });
  }

  function forget(op) {
    if (op.operationId) store.remove(op.operationId);
  }

  function createOperation({ operationType, scope, sessionKey }) {
    localSequence += 1;
    const op = {
      localId: localSequence,
      operationType,
      scope,
      sessionKey,
      ticket: null,
      operationId: null,
      admissionDeadline: null,
      issuedAt: null,
      dispatchedAt: null,
      intent: null,
      intentAvailable: false,
      // ID-F2: true once the server proved a payload fingerprint is bound,
      // false while it proved none is, null when unknown.
      bound: null,
      verificationMismatch: false,
      state: S.EDITING,
      outcome: null,
      note: null,
      transportNote: null,
      seq: 0,
      dispatches: 0,
      inflight: null,
      history: [],
    };
    operations.set(op.localId, op);
    return op;
  }

  function transition(op, next) {
    if (op.state === next) return true;
    const allowed = CREATION_TRANSITIONS[op.state] ?? [];
    if (!allowed.includes(next)) return false;
    op.history.push([op.state, next]);
    op.state = next;
    return true;
  }

  // Apply an authoritative classification to an operation. A terminal answer
  // always wins (it is a fact about the operation, whatever request carried
  // it); a non-terminal one only from the operation's latest request.
  function applyOutcome(op, classified, seq) {
    if (TERMINAL.has(op.state)) return false;
    if (!classified) return false;
    const terminal = TERMINAL.has(classified.state);
    if (!terminal && seq !== op.seq) return false;
    // Busy states resolve; anything else moves only along legal edges.
    if (BUSY.has(op.state) || UNRESOLVED.has(op.state) || op.state === S.EDITING) {
      if (op.state === S.EDITING) op.state = S.SENDING;
      if (!transition(op, classified.state)) {
        // e.g. PROCESSING → RETRYING is not legal; fall back through CHECKING.
        op.state = classified.state;
      }
    }
    op.outcome = classified;
    op.note = classified.note ?? null;
    if (classified.bound === true) op.bound = true;
    else if (classified.bound === false && op.bound !== true) op.bound = false;
    if (terminal) forget(op);
    return true;
  }

  const registry = {
    persistence: store,
    operations,
    now,
    exchange,
    remember,
    forget,
    createOperation,
    transition,
    applyOutcome,
    window: windowObject,

    /** The named session (created on first use). One host is attached at a time. */
    session(key, { operationType, scope } = {}) {
      if (typeof key !== 'string' || !SESSION_KEY.test(key)) throw new TypeError('Creation session key is invalid.');
      let session = sessions.get(key);
      if (!session) {
        if (!SAFE_TEXT.test(operationType ?? '') || !SAFE_TEXT.test(scope ?? '')) throw new TypeError('Creation session type/scope is invalid.');
        session = createCreationSession(registry, { key, operationType, scope });
        sessions.set(key, session);
      }
      return session;
    },

    sessions,
  };
  return registry;
}

function createCreationSession(registry, { key, operationType, scope }) {
  let host = null;
  let current = null;
  let issuing = null;
  let draftDiscarded = false;
  let refreshFailed = false;
  let discovery = null;
  // ID-Notes-F1 (N-F2): where discovery stands (never inferred from an empty
  // candidate list), and whether a creation was refused while it stood so.
  let discoveryPhase = D.NOT_PERFORMED;
  let discoveryRefused = false;
  let discoveryWaiting = false;
  // ID-Notes-F2: a new creation was refused beside offered operations.
  let candidatesRefused = false;
  // ID-F2: earlier unresolved operations offered for deliberate selection
  // (never merged into, or silently attached to, the current draft).
  let candidates = [];
  let candidatesVisible = CANDIDATES_SHOWN;
  let candidateCursor = null;
  let candidatesHidden = 0;
  // WP04A-F3: the operation a rendered native form was prepared for (its
  // ticket's, or the one it resumes), kept after takeover removed the ticket
  // field until that operation's own authoritative disposition is read.
  // Memory only (never storage); `discoveryEpoch` retires an obsolete answer
  // when a replacement form associates something else.
  let association = null;
  let discoveryEpoch = 0;
  // WP04A-F4 — the form's ownership, once its association was read: the
  // operation the form itself was prepared for (`op`, its adopted record), or
  // `op: null` when the server's privacy-preserving not-found answered (the
  // original is unavailable here, whatever the reason). It is independent of
  // `current`, the operation the recovery panel presents: selecting,
  // resolving or dismissing another one never changes it. While it holds
  // (ownerHeld) no ordinary Create starts anything; only an explicit Create
  // another that the server actually issues, a confirmed closed / rejected /
  // expired original, or the host's own completion of the original that
  // actually retired the form releases it. Memory only.
  //
  // WP04A-F5: a completion releases it only once the host says its form was
  // retired (formRetired: the rendered draft and baseline replaced by fresh
  // defaults, so no reopen, reset or restored document brings the original's
  // values back). A completion whose host could not retire its form keeps
  // (or takes) the guard instead, so the old draft never sits behind an
  // ordinary Create.
  let owner = null;
  const listeners = new Set();

  function ownerHeld() {
    if (!owner) return false;
    const op = owner.op;
    if (!op) return true;
    // `formRetired` is undefined only during the host's own success path.
    if (op.hostCompleted && op.formRetired !== false) return false;
    return !FRESH_ALLOWED.has(op.state);
  }

  // WP04A-F5: whether the host's success path retired its form. A host
  // without the hook has no rendered draft of its own to retire.
  function hostRetiredForm() {
    if (typeof host?.formRetired !== 'function') return true;
    try {
      return host.formRetired() === true;
    } catch {
      return false;
    }
  }

  // WP04A-F5: a completed operation whose form could not be retired becomes
  // the form's held original (an explicit Create another still works).
  function retainUnretired(op) {
    if (!owner || owner.op !== op) owner = { operationId: op.operationId, op };
  }

  // What the panel returns to once another operation is no longer presented:
  // the form's own held original (null when unavailable), else nothing.
  function restingCurrent() {
    return ownerHeld() ? owner.op : null;
  }

  function intentOfHost() {
    return host?.serialize ? host.serialize() : null;
  }

  function csrf() {
    try {
      return host?.csrfToken?.() || '';
    } catch {
      return '';
    }
  }

  function hostDraftUntouched() {
    if (typeof host?.draftDirty !== 'function') return false;
    try {
      return host.draftDirty() === false;
    } catch {
      return false;
    }
  }

  function draftChanged() {
    if (!current || !host?.serialize) return false;
    // After the host's own success path ran, its form no longer holds the
    // draft (it was reset): nothing newer is pending.
    if (current.hostCompleted) return false;
    // ID-05: a form that holds only its untouched defaults (after Discard
    // draft, or a host replaced with a fresh form) has no newer changes to
    // keep or review; an original confirmed created then completes normally.
    if (hostDraftUntouched()) return false;
    if (draftDiscarded) return true;
    if (!current.intent) {
      // ID-F2: nothing to compare with (the original's values are gone).
      // Any edit the user made is kept as newer, unsaved work; without a
      // host answer it is assumed to exist rather than silently dropped.
      try {
        return typeof host.draftDirty === 'function' ? host.draftDirty() === true : true;
      } catch {
        return true;
      }
    }
    try {
      return !creationIntentsEqual(current.intent, intentOfHost());
    } catch {
      return true;
    }
  }

  function notify(reason) {
    const view = session.view();
    listeners.forEach((listener) => {
      try { listener(view, reason); } catch { /* A listener never changes the outcome. */ }
    });
    try { host?.render?.(view, reason); } catch { /* Presentation only. */ }
  }

  function headers(extra = {}) {
    const token = csrf();
    return { Accept: 'application/json', ...(token ? { 'X-CSRF-Token': token } : {}), ...extra };
  }

  async function issueTicket() {
    const exchange = await registry.exchange(CREATION_PATHS.issue, {
      method: 'POST',
      headers: headers({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ operationType, scope }),
    });
    const creation = exchange.payload?.creation;
    if (exchange.response?.status === 201 && creation?.disposition === 'issued'
      && typeof creation.ticket === 'string' && OPERATION_ID.test(creation.operationId ?? '')) {
      return { ok: true, creation };
    }
    if (exchange.missingTransport) return { ok: false, kind: 'missing-transport' };
    // WP04A-F3: the authoritative refusal of an exclusive issuance (typed:
    // 409, CREATION_UNRESOLVED, disposition `unresolved`). Nothing was issued.
    if (exchange.response?.status === 409 && creation?.disposition === 'unresolved' && exchange.payload?.code === 'CREATION_UNRESOLVED') {
      return { ok: false, kind: 'unresolved', status: 409, code: 'CREATION_UNRESOLVED' };
    }
    return { ok: false, kind: 'issuance-failed', status: exchange.response?.status ?? null, code: exchange.payload?.code ?? null };
  }

  // One delivery of the retained intent (first dispatch or exact retry), or
  // (ID-F2) of re-entered values sent for verification only.
  async function deliver(op, { retry, intent = op.intent }) {
    const seq = ++op.seq;
    const { body, contentType } = creationRequestBody(intent, registry.window);
    const init = {
      method: intent.method,
      body,
      headers: headers({ 'Idempotency-Key': op.ticket, ...(contentType ? { 'Content-Type': contentType } : {}) }),
    };
    const exchange = await registry.exchange(intent.action, init);
    if (!exchange.dispatched) {
      if (op.dispatches === 0 && !retry) return { undispatched: true, kind: exchange.missingTransport ? 'missing-transport' : 'not-sent', seq };
      // Uncertainty stays; this attempt simply could not be sent.
      op.transportNote = exchange.missingTransport ? 'transportMissing' : 'requestFailed';
      return { seq, unsent: true };
    }
    op.dispatches += 1;
    op.dispatchedAt ??= registry.now();
    op.transportNote = null;
    registry.remember(op);
    const classified = exchange.error
      ? null
      : classifyCreationDisposition(exchange.payload?.creation, { purpose: 'deliver' });
    if (exchange.error) op.transportNote = retry ? 'requestFailed' : null;
    return { seq, classified: classified ?? { state: S.UNCONFIRMED }, payload: exchange.payload, response: exchange.response };
  }

  function settleNonTerminal(op, previous, seq) {
    // A busy op whose latest answer was absent returns to an unresolved
    // state. An older request's answer never ends a newer request's wait.
    if (seq !== op.seq) return;
    if (BUSY.has(op.state)) op.state = UNRESOLVED.has(previous) ? previous : S.UNCONFIRMED;
  }

  async function afterCreated(op, payload, response, { completing = false } = {}) {
    refreshFailed = false;
    if (session.current !== op) return;
    // WP04A-F4: another operation reviewed beside the form's held original
    // never completes the form (no host success path, no draft reset).
    if (!completing && (draftChanged() || (ownerHeld() && op !== owner.op))) {
      // The original result exists; newer edits are kept and NOT saved to it.
      try { await host?.refresh?.({ op, result: op.outcome?.result ?? null }); } catch { refreshFailed = true; }
      notify('created');
      return;
    }
    let outcome;
    op.hostCompleted = true;
    op.formRetired = undefined;
    try {
      outcome = await host?.onCreated?.(payload ?? { status: 'ok', creation: { disposition: 'committed', result: op.outcome?.result } }, response ?? null, { op, replayed: op.outcome?.replayed === true });
      op.hostCompleted = true;
      op.formRetired = hostRetiredForm();
      if (!op.formRetired) retainUnretired(op);
      if (session.current !== op) return;
    } catch {
      op.hostCompleted = true;
      op.formRetired = hostRetiredForm();
      if (!op.formRetired) retainUnretired(op);
      outcome = { refreshed: false };
    }
    if (outcome && outcome.refreshed === false) {
      refreshFailed = true;
      notify('created');
      return;
    }
    // The owning session acknowledged a normal success: its next Create is a
    // new intentional creation.
    if (session.current === op) {
      current = restingCurrent();
      draftDiscarded = false;
    }
    notify('completed');
  }

  async function handleDelivery(op, delivered, previous) {
    if (delivered.undispatched) {
      // Nothing left this page: the ticket is still unused and stays bound to
      // this session so the next activation reuses it (no extra issuance).
      op.state = S.EDITING;
      op.transportNote = null;
      if (session.current === op) {
        try { host?.onUndispatched?.(delivered.kind === 'missing-transport' ? 'noTransport' : 'issueFailed'); } catch { /* host */ }
        notify('undispatched');
      }
      return { kind: 'undispatched', reason: delivered.kind };
    }
    if (delivered.unsent) {
      settleNonTerminal(op, previous, delivered.seq);
      notify('unsent');
      return { kind: 'unresolved', state: op.state };
    }
    const applied = registry.applyOutcome(op, delivered.classified, delivered.seq);
    if (!applied) {
      settleNonTerminal(op, previous, delivered.seq);
      return { kind: 'stale', state: op.state };
    }
    if (session.current !== op) return { kind: 'detached', state: op.state };
    if (op.state === S.CREATED) {
      await afterCreated(op, delivered.payload, delivered.response);
      return { kind: 'created', payload: delivered.payload, response: delivered.response, op };
    }
    if (op.state === S.REJECTED) {
      try { host?.onRejected?.(op.outcome, delivered.payload, delivered.response); } catch { /* host */ }
      notify('rejected');
      return { kind: 'rejected', payload: delivered.payload, response: delivered.response, op };
    }
    if (op.outcome?.inputInvalid === true) {
      // ID-05: a typed pre-admission refusal of this very delivery. Its field
      // messages are shown as a refusal, and the issued operation is fenced
      // with an atomic Close: only a confirmed Close lets the corrected draft
      // become a new operation; an uncertain one keeps this one unresolved.
      op.inputRefused = true;
      try { host?.onRejected?.(op.outcome, delivered.payload, delivered.response); } catch { /* host */ }
      notify(op.state);
      await session.closeOriginal();
      return { kind: op.state === S.CLOSED ? 'rejected' : 'unresolved', state: op.state, op, payload: delivered.payload, response: delivered.response };
    }
    if (!TERMINAL.has(op.state)) {
      try { host?.onUnresolved?.(op.state); } catch { /* host */ }
    }
    notify(op.state);
    return { kind: TERMINAL.has(op.state) ? 'terminal' : 'unresolved', state: op.state, op };
  }

  async function startNew(intent) {
    const previous = current;
    const op = registry.createOperation({ operationType, scope, sessionKey: key });
    current = op;
    draftDiscarded = false;
    refreshFailed = false;
    candidatesRefused = false;
    op.intent = intent;
    op.intentAvailable = true;
    registry.transition(op, S.OBTAINING_TICKET);
    notify('obtaining-ticket');
    const issued = await issueTicket();
    if (!issued.ok && issued.kind === 'unresolved') {
      // WP04A-F3: the server's scoped check-and-issue found an earlier
      // operation here that may still create. Nothing was issued or sent;
      // the draft stays, the operation shown before (e.g. a recovered
      // created original) is shown again, and the listing is read again so
      // the earlier one is offered. Nothing is retried or sent by itself.
      registry.transition(op, S.EDITING);
      registry.operations.delete(op.localId);
      if (current === op) current = previous;
      candidatesRefused = true;
      try { host?.onUndispatched?.('issuanceUnresolved', { status: issued.status, code: issued.code }); } catch { /* host */ }
      discovery = null;
      discoveryPhase = D.NOT_PERFORMED;
      session.discover().catch(() => {});
      notify('issuance-unresolved');
      return { kind: 'undispatched', reason: 'issuance-unresolved' };
    }
    if (!issued.ok) {
      registry.transition(op, S.EDITING);
      registry.operations.delete(op.localId);
      // WP04A-F4: a refused explicit Create another keeps presenting what it
      // was chosen from while the form's original still holds.
      if (current === op) current = ownerHeld() ? previous : null;
      // ID-05: the typed issuance refusal (e.g. CREATION_SCOPE_NOT_FOUND for a
      // deleted parent) is passed on, so a host can keep its own wording.
      try { host?.onUndispatched?.(issued.kind === 'missing-transport' ? 'noTransport' : 'issueFailed', { status: issued.status ?? null, code: issued.code ?? null }); } catch { /* host */ }
      notify('issue-failed');
      return { kind: 'undispatched', reason: issued.kind };
    }
    // WP04A-F4: only an issued new operation releases the form's earlier
    // ownership (an explicit Create another, or an ordinary Create that was
    // allowed because nothing held it). Every refusal above kept it.
    owner = null;
    op.ticket = issued.creation.ticket;
    op.operationId = issued.creation.operationId;
    op.admissionDeadline = issued.creation.admissionDeadline ?? null;
    op.issuedAt = issued.creation.issuedAt ?? registry.now();
    // Recovery metadata before the domain request can leave.
    registry.remember(op);
    registry.transition(op, S.SENDING);
    notify('sending');
    return handleDelivery(op, await deliver(op, { retry: false }), S.SENDING);
  }

  // Reuse an issued, never-dispatched ticket (nothing was ever admitted).
  async function sendUnused(op, intent) {
    op.intent = intent;
    op.intentAvailable = true;
    registry.transition(op, S.SENDING);
    notify('sending');
    return handleDelivery(op, await deliver(op, { retry: false }), S.SENDING);
  }

  async function guarded(op, busyState, run) {
    const previous = op.state;
    if (BUSY.has(previous) || TERMINAL.has(previous)) return { kind: 'refused', reason: 'busy-or-terminal', state: previous };
    if (!registry.transition(op, busyState)) return { kind: 'refused', reason: 'illegal', state: previous };
    notify(busyState);
    const promise = run(previous);
    op.inflight = promise;
    try {
      return await promise;
    } finally {
      if (op.inflight === promise) op.inflight = null;
    }
  }

  async function exchangeStatusLike(op, url, init, purpose) {
    const seq = ++op.seq;
    const exchange = await registry.exchange(url, init);
    if (!exchange.dispatched) {
      op.transportNote = exchange.missingTransport ? 'transportMissing' : 'requestFailed';
      return { seq, unsent: true };
    }
    if (exchange.error) {
      op.transportNote = 'requestFailed';
      return { seq, unsent: true };
    }
    op.transportNote = null;
    const classified = classifyCreationDisposition(exchange.payload?.creation, { purpose });
    return { seq, classified, payload: exchange.payload, response: exchange.response };
  }

  async function handleStatusLike(op, answered, previous) {
    if (answered.unsent || !answered.classified) {
      settleNonTerminal(op, previous, answered.seq);
      if (session.current === op) notify('unsent');
      return { kind: 'unresolved', state: op.state };
    }
    const applied = registry.applyOutcome(op, answered.classified, answered.seq);
    if (!applied) {
      settleNonTerminal(op, previous, answered.seq);
      return { kind: 'stale', state: op.state };
    }
    if (session.current !== op) return { kind: 'detached', state: op.state };
    if (op.state === S.CREATED) {
      await afterCreated(op, answered.payload, answered.response);
      return { kind: 'created', op };
    }
    notify(op.state);
    return { kind: TERMINAL.has(op.state) ? 'terminal' : 'unresolved', state: op.state, op };
  }

  // ID-Notes-F1 (N-F2): a host that declares it needs discovery
  // (`requiresDiscovery`, app-dialogs.js data-creation-discover) never starts a
  // NEW operation until discovery has completed: one pending, never run, or
  // unavailable cannot show that no earlier submission is still unresolved.
  // An unavailable one refuses (its own retry is offered); one pending (or
  // never run, which starts it now) is waited for, and the press is decided
  // again from what it found, with the intent captured at the press. Work on
  // the current operation (retry, check, Close, verification) is not gated.
  function discoveryRefusal() {
    discoveryRefused = true;
    notify('discovery-required');
    return Promise.resolve({ kind: 'refused', reason: 'discovery-unavailable' });
  }

  //
  // ID-Notes-F2 (N-F2): a completed discovery is not clearance. While it
  // offers any earlier operation (issued or accepted, stored or server-only,
  // selected or not, on this page or beyond its cursor/counts), that
  // operation's original may still arrive, so no NEW operation starts and no
  // unused ticket is sent: the press is refused, the draft kept, and the
  // existing recovery actions stay offered. Only resolving every offered
  // operation (select → Check/Close/recover, or an authoritative not-found)
  // clears it, and the next creation still needs the user's own Create.
  function candidatesOutstanding() {
    return candidates.length > 0 || Boolean(candidateCursor) || candidatesHidden > 0;
  }

  function candidateRefusal() {
    candidatesRefused = true;
    notify('candidates-unresolved');
    return Promise.resolve({ kind: 'refused', reason: 'unresolved-candidates' });
  }

  function discoveryGate(intent, waited) {
    if (host?.requiresDiscovery !== true) return null;
    if (discoveryPhase === D.COMPLETE) return candidatesOutstanding() ? candidateRefusal() : null;
    if (discoveryPhase === D.UNAVAILABLE || waited) return discoveryRefusal();
    discoveryWaiting = true;
    const waiting = session.discover();
    notify('discovery-waiting');
    issuing = waiting.then(() => {
      issuing = null;
      discoveryWaiting = false;
      return decide(intent, { waited: true });
    }, () => {
      issuing = null;
      discoveryWaiting = false;
      return discoveryRefusal();
    });
    return issuing;
  }

  // What a Create press does with its captured intent.
  function decide(intent, { waited = false } = {}) {
    if (current) {
      if (current.state === S.EDITING && current.ticket && current.dispatches === 0) {
        // Its first domain POST is a new creation: gated like startNew.
        const gatedUnused = discoveryGate(intent, waited);
        if (gatedUnused) return gatedUnused;
        issuing = sendUnused(current, intent).finally(() => { issuing = null; });
        return issuing;
      }
      if (UNRESOLVED.has(current.state)) {
        // Never a second operation while the first is unresolved. An
        // unchanged draft is the original submission: resend it exactly.
        if (current.intent && creationIntentsEqual(current.intent, intent) && !draftDiscarded) return session.retryOriginal();
        notify('changed-draft');
        return Promise.resolve({ kind: 'refused', reason: 'unresolved-original', state: current.state });
      }
      if (BUSY.has(current.state)) return current.inflight ?? Promise.resolve({ kind: 'refused', reason: 'busy' });
      if (!FRESH_ALLOWED.has(current.state)) {
        notify('explicit-required');
        return Promise.resolve({ kind: 'refused', reason: 'explicit-create-another-required', state: current.state });
      }
    }
    // WP04A-F4: whatever is presented (another reviewed operation, resolved
    // or not, or nothing after an unavailable original), the form's own held
    // original still needs an explicit choice before anything new starts.
    if (ownerHeld()) {
      notify('explicit-required');
      return Promise.resolve({ kind: 'refused', reason: 'explicit-create-another-required', state: owner.op?.state ?? 'original-unavailable' });
    }
    const gated = discoveryGate(intent, waited);
    if (gated) return gated;
    issuing = startNew(intent).finally(() => { issuing = null; });
    return issuing;
  }

  function unresolvedKnown() {
    return (current !== null && !TERMINAL.has(current.state))
      || candidates.length > 0 || Boolean(candidateCursor) || candidatesHidden > 0;
  }

  const session = {
    key,
    operationType,
    scope,

    get current() { return current; },
    get host() { return host; },

    /** Attach a host (replacing any earlier one) and show it the current state. */
    attach(nextHost) {
      host = nextHost;
      notify('attached');
      return () => { if (host === nextHost) host = null; };
    },

    detach(oldHost) {
      if (!oldHost || host === oldHost) host = null;
    },

    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },

    busy() {
      return Boolean(issuing) || (current !== null && BUSY.has(current.state));
    },

    unresolved() {
      return current !== null && UNRESOLVED.has(current.state);
    },

    /** Keep the dialog draft across close/reopen while anything needs the user. */
    retainsDraft() {
      // WP04A-F4: the draft of a form whose own original still holds.
      if (ownerHeld()) return true;
      if (!current) return false;
      if (BUSY.has(current.state) || UNRESOLVED.has(current.state)) return true;
      // Once the host's success path ran, its form is a fresh draft again.
      if (current.state === S.CREATED) return !current.hostCompleted && (draftChanged() || refreshFailed);
      return [S.DELETED_RESULT, S.REPLACED_TIMELINE].includes(current.state);
    },

    draftChanged,

    /**
     * The Create action. Captures the intent first, then (only if no
     * operation of this session is unresolved) obtains a ticket and
     * dispatches. Concurrent activations share one pending creation.
     */
    submit() {
      if (issuing) return issuing;
      if (current && BUSY.has(current.state)) return current.inflight ?? Promise.resolve({ kind: 'refused', reason: 'busy' });
      let intent;
      try {
        intent = intentOfHost();
        if (!intent) throw new TypeError('No intent.');
      } catch {
        try { host?.onUndispatched?.('serializeFailed'); } catch { /* host */ }
        return Promise.resolve({ kind: 'undispatched', reason: 'serialization-failed' });
      }
      return decide(intent);
    },

    /** Resend the retained original intent under the original ticket. */
    retryOriginal() {
      const op = current;
      if (!op?.ticket) return Promise.resolve({ kind: 'refused', reason: 'no-operation' });
      if (!op.intent) return Promise.resolve({ kind: 'refused', reason: 'intent-unavailable' });
      return guarded(op, S.RETRYING, async (previous) => handleDelivery(op, await deliver(op, { retry: true }), previous));
    },

    /**
     * ID-F2 (case B) — verification of re-entered values after the original
     * intent was lost (reload, native navigation). Allowed only once the
     * server has proven that the operation's payload fingerprint is bound;
     * the request travels under the verification-only recovery ticket, so
     * the server itself refuses to bind it to an unbound operation (case C)
     * whatever this client believes. On an exact match the server completes
     * or replays the original, and the re-entered values are adopted as the
     * original (the fingerprint proved them equal). Otherwise the answer is
     * payload-mismatch: nothing is created or changed, the draft stays, the
     * re-entered values are *not* recorded as the original, and no key is
     * minted.
     */
    retryWithCurrentDraft() {
      const op = current;
      if (!op?.ticket || op.intent) return Promise.resolve({ kind: 'refused', reason: 'not-reentry' });
      if (op.bound !== true) {
        notify('verification-unavailable');
        return Promise.resolve({ kind: 'refused', reason: 'original-unbound', state: op.state });
      }
      let intent;
      try {
        intent = intentOfHost();
        if (!intent) throw new TypeError('No intent.');
      } catch {
        return Promise.resolve({ kind: 'refused', reason: 'serialization-failed' });
      }
      draftDiscarded = false;
      return guarded(op, S.RETRYING, async (previous) => {
        const delivered = await deliver(op, { retry: true, intent });
        const kind = delivered.payload?.creation?.disposition;
        if (delivered.seq === op.seq && !delivered.unsent && !delivered.undispatched) {
          op.verificationMismatch = kind === 'payload-mismatch';
          // Only an answer that required the bound fingerprint to match
          // proves the re-entered values are the original's.
          if (VERIFIED_MATCH.has(kind) && !op.intent) {
            op.intent = intent;
            op.intentAvailable = true;
          }
        }
        return handleDelivery(op, delivered, previous);
      });
    },

    /** Authoritative read-only status; never creates. */
    checkResult() {
      const op = current;
      if (!op?.ticket) return Promise.resolve({ kind: 'refused', reason: 'no-operation' });
      return guarded(op, S.CHECKING, async (previous) => handleStatusLike(op, await exchangeStatusLike(op, CREATION_PATHS.status, {
        method: 'GET', headers: { Accept: 'application/json', 'Idempotency-Key': op.ticket },
      }, 'status'), previous));
    },

    /**
     * Atomic server Close of the original operation (not a local discard).
     * The confirmed disposition decides: closed → a new creation may start;
     * committed → the existing result is recovered; anything uncertain keeps
     * the original operation.
     */
    closeOriginal() {
      const op = current;
      if (!op?.ticket) return Promise.resolve({ kind: 'refused', reason: 'no-operation' });
      return guarded(op, S.CLOSING, async (previous) => handleStatusLike(op, await exchangeStatusLike(op, CREATION_PATHS.close, {
        method: 'POST', headers: headers({ 'Idempotency-Key': op.ticket }),
      }, 'close'), previous));
    },

    /** Local draft discard only: the operation and its recovery remain. */
    discardDraft() {
      try { host?.resetDraft?.(); } catch { /* host */ }
      if (current?.state === S.CREATED && !(ownerHeld() && current !== owner.op)) {
        // Discarding newer edits after a confirmed creation completes it.
        const op = current;
        draftDiscarded = false;
        return afterCreated(op, null, null, { completing: true });
      }
      if (current && (UNRESOLVED.has(current.state) || BUSY.has(current.state))) draftDiscarded = true;
      notify('draft-discarded');
      return Promise.resolve();
    },

    /** Explicit, user-requested separate creation from the current draft. */
    createAnother() {
      // WP04A-F4: also from an unavailable original (nothing presented), and
      // beside a resolved other operation while the form's original holds.
      const held = ownerHeld();
      if (current ? !TERMINAL.has(current.state) : !held) return Promise.resolve({ kind: 'refused', reason: 'not-terminal' });
      if (host?.allowCreateAnother !== true && (held || !FRESH_ALLOWED.has(current.state))) {
        return Promise.resolve({ kind: 'refused', reason: 'host-disallows' });
      }
      let intent;
      try {
        intent = intentOfHost();
      } catch {
        return Promise.resolve({ kind: 'undispatched', reason: 'serialization-failed' });
      }
      // Explicit and rare: refused outright until discovery has completed,
      // and (ID-Notes-F2) while any other offered operation is unresolved.
      if (host?.requiresDiscovery === true && discoveryPhase !== D.COMPLETE) return discoveryRefusal();
      if (host?.requiresDiscovery === true && candidatesOutstanding()) return candidateRefusal();
      issuing = startNew(intent).finally(() => { issuing = null; });
      return issuing;
    },

    /** Retry only the host's read/refresh after a confirmed creation. */
    async retryRefresh() {
      if (current?.state !== S.CREATED) return { kind: 'refused' };
      const op = current;
      try {
        const outcome = await host?.refresh?.({ op, result: op.outcome?.result ?? null });
        refreshFailed = outcome?.refreshed === false;
      } catch {
        refreshFailed = true;
      }
      // A successful refresh completes a creation whose draft was unchanged.
      if (!refreshFailed && !draftChanged() && session.current === op && !(ownerHeld() && op !== owner.op)) {
        current = restingCurrent();
        notify('completed');
        return { kind: 'refreshed' };
      }
      notify('refresh');
      return { kind: refreshFailed ? 'refresh-failed' : 'refreshed' };
    },

    /** Forget a confirmed terminal operation the user has acknowledged. */
    acknowledge() {
      if (current && TERMINAL.has(current.state)) {
        // WP04A-F4: presentation only. The form's own held original is not
        // dismissed (its guard stays); a reviewed other operation gives the
        // panel back to that original (or to its unavailability).
        if (ownerHeld()) {
          if (current === owner.op) return;
          current = owner.op;
          refreshFailed = false;
          notify('acknowledged');
          return;
        }
        current = null;
        draftDiscarded = false;
        refreshFailed = false;
        notify('acknowledged');
      }
    },

    /** Review hook for a created original with newer edits (host-defined). */
    reviewChanges() {
      if (current?.state !== S.CREATED) return false;
      try { host?.reviewChanges?.({ op: current, result: current.outcome?.result ?? null }); } catch { /* host */ }
      return true;
    },

    /**
     * Adopt an operation recovered from the server (after reload, without
     * storage, or after signing in again). Its intent is unavailable.
     */
    adopt({ operationId, ticket = null, classified, dispatchedAt = null, associated = false }) {
      if (current && !TERMINAL.has(current.state)) return false;
      const op = registry.createOperation({ operationType, scope, sessionKey: key });
      op.operationId = operationId;
      // WP04A-F3: the operation this rendered form itself was prepared for.
      op.associated = associated === true;
      op.ticket = ticket;
      op.dispatchedAt = dispatchedAt;
      op.dispatches = 1; // may have been dispatched by the earlier page
      op.state = S.SENDING;
      op.recovered = true;
      current = op;
      registry.applyOutcome(op, classified ?? { state: S.UNCONFIRMED }, op.seq);
      if (TERMINAL.has(op.state)) registry.forget(op);
      notify('recovered');
      return true;
    },

    /**
     * WP04A-F3 — associate the rendered form with the operation it was
     * prepared for (operation id only; non-secret). Discovery then reads that
     * operation itself (POST /creation-operations/recover: owner, type and
     * scope checked) before anything else, and adopts it whatever its state,
     * committed included, so the form keeps its identity instead of
     * appearing fresh. A replacement form re-associates (null for none): a
     * discovery still running for the previous association is retired and
     * its answer ignored. Only an authoritative answer settles it.
     */
    associate(operationId) {
      const next = typeof operationId === 'string' && OPERATION_ID.test(operationId) ? operationId : null;
      // WP04A-F4: the same form bound again (its rendered association is the
      // one already pending or already owned) keeps everything. A different
      // form takes the session's ownership with it: the earlier form's
      // ownership is not this one's.
      if ((association?.operationId ?? owner?.operationId ?? null) === next) return;
      owner = null;
      association = next ? { operationId: next } : null;
      discoveryEpoch += 1;
      if (discoveryPhase === D.PENDING || (next && current?.operationId !== next)) {
        discovery = null;
        discoveryPhase = D.NOT_PERFORMED;
      }
    },

    /** WP04A-F3 — the operation id still associated with the form, or null. */
    get association() { return association?.operationId ?? null; },

    /**
     * WP04A-F4 — the form's settled ownership (non-secret): its operation id,
     * that operation's state as last read (`original-unavailable` after the
     * server's not-found), and whether it still holds new creation.
     */
    get ownership() {
      if (!owner) return null;
      return { operationId: owner.operationId, state: owner.op ? owner.op.state : 'original-unavailable', held: ownerHeld() };
    },

    /**
     * Find this session's earlier unresolved operations: this browser's
     * minimal metadata (if any) and the server's owner-scoped listing (works
     * with storage unavailable or cleared). Stored candidates are resolved
     * through POST /creation-operations/recover; an operation the server
     * does not attribute to this owner is never shown.
     *
     * ID-F2 — exactly one unambiguous unresolved operation is adopted: the
     * single one this session stored, or else the single one known at all
     * (a lone listed *admitted* one is recovered for that). With more than
     * one, none is attached: each stays a distinct candidate offered for
     * deliberate selection (`select`), with further listing pages behind
     * `showMoreCandidates`. Unused tickets found only by the listing are
     * offered, never adopted: their original may still arrive.
     */
    //
    // ID-Notes-F1 (N-F2): discovery is a state (discoveryState), never an
    // empty answer. A listing or recover read that is not authoritative (not
    // sent, failed, not OK, malformed) makes the whole attempt `unavailable`:
    // nothing is adopted, offered or forgotten from it, and it may be run
    // again (retryDiscovery, or the panel's Check for earlier submissions).
    // Only an authoritative not-found drops a stored entry.
    discover() {
      if (discovery && discoveryPhase !== D.UNAVAILABLE) return discovery;
      discoveryPhase = D.PENDING;
      const epoch = discoveryEpoch;
      const associated = association;
      const attempt = (async () => {
        // WP04A-4: a host may settle something of its own before the
        // listing is read (`host.beforeDiscovery`). However that ends,
        // discovery runs. WP04A-F1: the standalone New Page no longer uses it
        // (app-dialogs.js appDialogTakeOverNativeForm): a ticket its render
        // carried is never closed by script, and is listed and offered like
        // any other earlier operation.
        try { await host?.beforeDiscovery?.(); } catch { /* discovery decides */ }
        // WP04A-F3: the form's own associated operation, read by its id
        // (never inferred from the unresolved-only listing, which omits a
        // committed one). A failed read makes the attempt unavailable: the
        // association stays, new creation stays fenced, and it can be retried.
        let associatedAnswer;
        if (associated && current?.operationId !== associated.operationId) {
          associatedAnswer = await recoverOperation(associated.operationId);
        }
        const stored = registry.persistence.list()
          .filter((entry) => entry.t === operationType && entry.s === scope && (!entry.k || entry.k === key));
        const listing = await fetchCandidatePage(null);
        const found = [];
        const settledIds = [];
        for (const entry of stored) {
          if (current?.operationId === entry.id) continue;
          const answer = await recoverOperation(entry.id);
          if (!answer) continue;
          // Settled outcomes of other browsers' work are not news; only this
          // browser's own stored metadata reports a settled result once.
          found.push({ ...answer, dispatchedAt: entry.d, own: entry.k === key });
          if (TERMINAL.has(answer.classified.state)) settledIds.push(entry.id);
        }
        // Every read answered: only now is anything stored forgotten.
        settledIds.forEach((id) => registry.persistence.remove(id));
        const storedIds = new Set(stored.map((entry) => entry.id));
        const unresolvedStored = found.filter((item) => !TERMINAL.has(item.classified.state));
        const listedOnly = listing.candidates.filter((item) => !storedIds.has(item.operationId));
        // Ambiguity is judged on evidence of a dispatched submission: this
        // browser's own records and *admitted* listed operations. An unused
        // ticket seen only in the listing (e.g. a native form never sent) is
        // offered, but neither adopted nor allowed to hide an admitted one.
        const listedAdmitted = listedOnly.filter((item) => item.category === 'submitted-unresolved');
        const competing = unresolvedStored.length + listedAdmitted.length + listing.hiddenAdmitted;
        if (epoch !== discoveryEpoch) return { stale: true };
        let adopted = null;
        const ownStored = unresolvedStored.filter((item) => item.own);
        if (associatedAnswer) adopted = { ...associatedAnswer, associated: true };
        else if (unresolvedStored.length === 1 && competing === 1) adopted = unresolvedStored[0];
        else if (ownStored.length === 1) adopted = ownStored[0];
        else if (unresolvedStored.length === 0 && listedAdmitted.length === 1 && competing === 1) {
          adopted = await recoverOperation(listedAdmitted[0].operationId);
          if (adopted && TERMINAL.has(adopted.classified.state)) adopted = null;
          if (epoch !== discoveryEpoch) return { stale: true };
        }
        // The association is settled into the form's ownership: adopted as
        // the current operation (its identity kept), already current, or
        // (WP04A-F4) answered not-found. The privacy-preserving not-found
        // does not say why (unknown, another owner or scope, removed by a
        // restore), and it is no proof that this draft is a fresh creation:
        // the ownership stays as an unavailable original, still fenced.
        let settledOwner;
        if (associated && association === associated) {
          if (associatedAnswer !== undefined || current?.operationId === associated.operationId) {
            association = null;
            settledOwner = associated.operationId;
          }
        }
        const offered = [
          ...unresolvedStored.map((item) => ({ operationId: item.operationId, category: item.classified.note === 'notReceived' ? 'unused' : 'submitted-unresolved', issuedAt: listing.issuedAt.get(item.operationId) ?? item.dispatchedAt ?? null })),
          ...listedOnly,
        ].filter((item) => item.operationId !== adopted?.operationId);
        candidates = dedupeCandidates(offered);
        candidatesHidden = listing.hidden;
        candidateCursor = listing.nextCursor;
        discoveryPhase = D.COMPLETE;
        discoveryRefused = false;
        if (adopted) session.adopt(adopted);
        else {
          const settled = found.find((item) => TERMINAL.has(item.classified.state));
          if (candidates.length === 0 && settled) session.adopt(settled);
          else notify('candidates');
        }
        if (settledOwner) {
          owner = { operationId: settledOwner, op: current?.operationId === settledOwner ? current : null };
          if (owner.op) owner.op.associated = true;
          notify('ownership');
        }
        return {
          found: adopted ? [adopted, ...found.filter((item) => item !== adopted)] : found,
          candidates: candidates.slice(),
          storageAvailable: registry.persistence.available,
          state: session.discoveryState(),
        };
      })();
      // One attempt runs at a time (a new one only after this one failed).
      // WP04A-F3: an attempt retired by a re-association decides nothing;
      // the current association's own attempt does.
      discovery = attempt.then((answer) => {
        if (answer?.stale !== true) return answer;
        return session.discover();
      }, () => {
        if (epoch !== discoveryEpoch) return session.discover();
        discoveryPhase = D.UNAVAILABLE;
        notify('discovery-unavailable');
        return { found: [], candidates: candidates.slice(), storageAvailable: registry.persistence.available, state: D.UNAVAILABLE };
      });
      notify('discovery-pending');
      return discovery;
    },

    /**
     * ID-Notes-F1 (N-F2) — where discovery stands: `not-performed`,
     * `pending`, `unavailable`, `unresolved` (completed, and an unresolved
     * operation is known: the current one, an offered candidate, or more
     * beyond the page read) or `complete` (completed, none known).
     */
    discoveryState() {
      if (discoveryPhase !== D.COMPLETE) return discoveryPhase;
      return unresolvedKnown() ? D.UNRESOLVED : D.COMPLETE;
    },

    /** Run discovery again after it was unavailable (or never ran). */
    retryDiscovery() {
      if (discoveryPhase === D.PENDING || discoveryPhase === D.COMPLETE) return discovery ?? Promise.resolve(null);
      return session.discover();
    },

    /**
     * ID-Notes-F1 (N-F2) — whether an unkeyed native submission of this
     * session's form could not bypass an operation that may still complete:
     * nothing of this session is being sent, unresolved or retained, and (for
     * a host that requires discovery) discovery completed and found nothing
     * unresolved. Anything less is a refusal, never a shortcut.
     */
    nativeFallbackAllowed() {
      if (ownerHeld()) return false;
      if (session.busy() || session.unresolved() || session.retainsDraft()) return false;
      if (current !== null && !TERMINAL.has(current.state)) return false;
      if (host?.requiresDiscovery === true) return session.discoveryState() === D.COMPLETE;
      return true;
    },

    /** The candidates currently offered for deliberate selection. */
    get candidates() { return candidates.slice(); },

    /**
     * ID-F2 — deliberately review one earlier unresolved operation (never
     * merged into another's draft). Its identity comes from `recover`; the
     * intent is unavailable, so the recovery rules of case B or C apply.
     */
    async select(operationId) {
      if (current && !TERMINAL.has(current.state)) return { kind: 'refused', reason: 'unresolved-current' };
      if (!candidates.some((item) => item.operationId === operationId)) return { kind: 'refused', reason: 'not-a-candidate' };
      let answer;
      try {
        answer = await recoverOperation(operationId);
      } catch {
        // ID-Notes-F1 (N-F2): an unanswered read is not "gone": it stays offered.
        notify('candidates');
        return { kind: 'unavailable', reason: 'discovery-unavailable' };
      }
      candidates = candidates.filter((item) => item.operationId !== operationId);
      if (!answer) {
        notify('candidates');
        return { kind: 'unavailable' };
      }
      if (current && !TERMINAL.has(current.state)) return { kind: 'refused', reason: 'unresolved-current' };
      session.adopt(answer);
      return { kind: 'selected', state: current?.state ?? null };
    },

    /** ID-F2 — show more candidates, reading the next listing page if needed. */
    async showMoreCandidates() {
      candidatesVisible += CANDIDATES_SHOWN;
      // ID-Notes-F2: unresolved operations counted beyond what was listed,
      // with no cursor to them, are reconciled by reading the first page
      // again (it lists only what is still unresolved), so the fence they
      // hold neither vanishes unread nor stays after they were resolved.
      if (candidates.length < candidatesVisible && (candidateCursor || candidatesHidden > 0)) {
        let page;
        try {
          page = await fetchCandidatePage(candidateCursor);
        } catch {
          // The page could not be read: what is offered, and the cursor to
          // the rest, stay as they were.
          candidatesVisible -= CANDIDATES_SHOWN;
          notify('candidates');
          return { kind: 'unavailable', reason: 'discovery-unavailable' };
        }
        candidates = dedupeCandidates([...candidates, ...page.candidates
          .filter((item) => item.operationId !== current?.operationId)]);
        candidateCursor = page.nextCursor;
        candidatesHidden = page.hidden;
      }
      notify('candidates');
      return { kind: 'candidates', shown: Math.min(candidates.length, candidatesVisible) };
    },

    /** A render model of the session for the default recovery UI. */
    view() {
      // WP04A-F4: the form's held ownership is described beside whatever is
      // presented; with nothing presented, the held original itself is.
      const held = ownerHeld();
      const presented = current ?? (held ? owner.op : null);
      return describeCreationSession({
        op: presented, draftChanged: draftChanged(), draftDiscarded, refreshFailed, host, operationType, scope,
        owner: held ? { unavailable: owner.op === null, presented: presented !== null && presented === owner.op } : null,
        candidates: candidates.slice(0, candidatesVisible),
        moreCandidates: candidates.length > candidatesVisible || Boolean(candidateCursor) || candidatesHidden > 0,
        discovery: host?.requiresDiscovery === true ? { state: discoveryPhase, refused: discoveryRefused, waiting: discoveryWaiting, fenced: candidatesRefused && candidatesOutstanding() } : null,
      });
    },
  };

  // ID-F2 — one bounded page of the owner-scoped listing, reduced to the
  // unresolved operations it names (admitted first, then unused). `hidden`
  // estimates unresolved operations beyond this page from the server's
  // scope totals, so they are never reported as absent.
  async function fetchCandidatePage(cursor) {
    const query = new URLSearchParams({ operationType, scope, limit: String(DISCOVERY_PAGE_SIZE) });
    if (cursor) query.set('cursor', cursor);
    const listing = await registry.exchange(`${CREATION_PATHS.list}?${query.toString()}`, { method: 'GET', headers: { Accept: 'application/json' } });
    const creation = listing.payload?.creation;
    // ID-Notes-F1 (N-F2): only a whole listing answer counts. A request not
    // sent, failed, refused or malformed is unavailable, never "none listed".
    if (!listing.dispatched || listing.error || listing.response?.ok !== true
      || creation?.disposition !== 'listed' || !Array.isArray(creation.operations)) {
      throw new CreationDiscoveryUnavailable('The creation listing could not be read.');
    }
    const rows = creation.operations;
    const issuedAt = new Map();
    const pageCandidates = [];
    let lastRank = null;
    rows.forEach((op) => {
      if (!OPERATION_ID.test(op?.operationId ?? '')) return;
      if (Number.isSafeInteger(op.issuedAt)) issuedAt.set(op.operationId, op.issuedAt);
      if (Number.isInteger(op.rank)) lastRank = op.rank;
      if (op.category !== 'submitted-unresolved' && op.category !== 'unused') return;
      if (current?.operationId === op.operationId) return;
      pageCandidates.push({ operationId: op.operationId, category: op.category, issuedAt: Number.isSafeInteger(op.issuedAt) ? op.issuedAt : null });
    });
    // Past the unresolved ranks, further pages hold history only.
    const nextCursor = typeof creation?.nextCursor === 'string' && lastRank !== null && lastRank < 2 ? creation.nextCursor : null;
    const counts = creation?.counts;
    const known = (Number.isSafeInteger(counts?.accepted) ? counts.accepted : 0) + (Number.isSafeInteger(counts?.unused) ? counts.unused : 0);
    const seenUnresolved = rows.filter((op) => op?.category === 'submitted-unresolved' || op?.category === 'unused').length;
    const seenAdmitted = rows.filter((op) => op?.category === 'submitted-unresolved').length;
    const hidden = cursor === null && counts ? Math.max(0, known - seenUnresolved) : 0;
    const hiddenAdmitted = cursor === null && Number.isSafeInteger(counts?.accepted) ? Math.max(0, counts.accepted - seenAdmitted) : 0;
    return { candidates: pageCandidates, nextCursor, hidden, hiddenAdmitted, issuedAt };
  }

  // Identity and authoritative status of one operation this owner holds.
  async function recoverOperation(operationId) {
    const answer = await registry.exchange(CREATION_PATHS.recover, {
      method: 'POST',
      headers: headers({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ operationType, scope, operationId }),
    });
    const creation = answer.payload?.creation;
    // ID-Notes-F1 (N-F2): only the server's own not-found (or an operation it
    // does not attribute to this owner) means there is nothing to recover; an
    // unanswered or unreadable read is unavailable.
    if (creation?.disposition === 'not-found' || answer.payload?.code === 'CREATION_OPERATION_NOT_FOUND') return null;
    if (!answer.dispatched || answer.error || !creation) throw new CreationDiscoveryUnavailable('The operation could not be recovered.');
    const classified = classifyCreationDisposition(creation, { purpose: 'recover' });
    if (!classified) throw new CreationDiscoveryUnavailable('The operation answer was not recognized.');
    if (classified.note === 'unavailableOwner') return null;
    return {
      operationId,
      ticket: typeof creation.recoveryTicket === 'string' ? creation.recoveryTicket : null,
      classified,
      dispatchedAt: null,
    };
  }

  return session;
}

const DISCOVERY_PAGE_SIZE = 20;
const CANDIDATES_SHOWN = 5;
// Delivery answers that the server can only give when the delivered content
// matched the bound fingerprint (ID-F2 verification).
const VERIFIED_MATCH = new Set(['committed', 'rejected', 'execution-failed']);

function dedupeCandidates(list) {
  const seen = new Set();
  return list.filter((item) => {
    if (!item?.operationId || seen.has(item.operationId)) return false;
    seen.add(item.operationId);
    return true;
  });
}

function describeCandidate(item) {
  const when = Number.isSafeInteger(item.issuedAt) ? new Date(item.issuedAt).toLocaleString() : null;
  const what = item.category === 'unused' ? 'not received yet' : 'received, not confirmed';
  return when ? `Started ${when} · ${what}` : `Earlier submission · ${what}`;
}

// ── Presentation model ──────────────────────────────────────────────────

/**
 * What the shared recovery UI shows for a session. Normal creation (no
 * operation, or one sending for the first time) shows nothing.
 */
export function describeCreationSession({ op, draftChanged = false, draftDiscarded = false, refreshFailed = false, host = null, operationType = '', scope = '', candidates = [], moreCandidates = false, discovery = null, owner = null }) {
  const M = CREATION_MESSAGES;
  const recoveryLocation = `${CREATION_PATHS.recovery}?${new URLSearchParams({ operationType, scope }).toString()}`;
  const base = { state: op?.state ?? S.EDITING, visible: false, busy: Boolean(op && BUSY.has(op.state)), messages: [], actions: [], candidates: [], tone: 'warning', recoveryLocation, location: null };
  // ID-Notes-F1 (N-F2): a discovery that is required but could not complete
  // is said as such (never as "no earlier submission"), with its own retry.
  // These states concern no operation, so the page hint (`hint: false`) is
  // not raised for them; the dialog says it.
  const discoveryUnavailable = discovery?.state === D.UNAVAILABLE;
  // WP04A-F4: the form's own original is unavailable (the server's generic
  // not-found) and nothing else is presented. Its guard is shown, never
  // dismissed: only an explicit Create another continues from this draft.
  if (!op && owner?.unavailable) {
    const view = { ...base, visible: true, state: 'original-unavailable', messages: [M.ownerUnavailable] };
    if (candidates.length > 0 || moreCandidates) {
      view.messages.push(M.candidatesOther);
      if (discovery?.fenced === true) view.messages.push(M.candidatesFenced);
      view.candidates = candidates.map((item) => ({ id: item.operationId, label: describeCandidate(item) }));
    }
    if (discoveryUnavailable) view.messages.push(M.discoveryUnavailableOther);
    if (host?.allowCreateAnother) view.actions.push({ id: 'create-another', label: 'Create another', kind: 'primary', disabled: false });
    if (moreCandidates) view.actions.push({ id: 'more', label: 'Show more', kind: 'secondary', disabled: false });
    if (discoveryUnavailable) view.actions.push({ id: 'discover', label: 'Check for earlier submissions', kind: 'secondary', disabled: false });
    view.actions.push({ id: 'all', label: 'All submissions', kind: 'link', href: recoveryLocation, disabled: false });
    return view;
  }
  const idle = !op || op.state === S.EDITING || op.state === S.OBTAINING_TICKET || (op.state === S.SENDING && op.dispatches === 0 && !op.recovered);
  // WP04A-F4: another operation is presented while the form's own original
  // still holds new creation.
  const otherHeld = Boolean(owner) && !owner.presented;
  if (!op && discoveryUnavailable) {
    return {
      ...base, visible: true, state: 'discovery-unavailable', hint: false, messages: [M.discoveryUnavailable],
      actions: [
        { id: 'discover', label: 'Check for earlier submissions', kind: 'primary', disabled: false },
        { id: 'all', label: 'All submissions', kind: 'link', href: recoveryLocation, disabled: false },
      ],
    };
  }
  if (!op && discovery?.state === D.PENDING && (discovery.waiting === true || discovery.refused === true)) {
    return { ...base, visible: true, busy: true, state: 'discovery-pending', hint: false, messages: [M.discoveryPending] };
  }
  if (idle) {
    // ID-F2: earlier unresolved operations offered for deliberate selection.
    if (candidates.length === 0 || (op && op.state !== S.EDITING)) return base;
    const offered = { ...base, visible: true, state: 'candidates' };
    offered.messages.push(candidates.length === 1 && !moreCandidates ? M.candidatesOne : M.candidatesMany);
    if (discovery?.fenced === true) offered.messages.push(M.candidatesFenced);
    offered.candidates = candidates.map((item) => ({ id: item.operationId, label: describeCandidate(item) }));
    if (moreCandidates) offered.actions.push({ id: 'more', label: 'Show more', kind: 'secondary', disabled: false });
    offered.actions.push({ id: 'all', label: 'All submissions', kind: 'link', href: recoveryLocation, disabled: false });
    return offered;
  }
  const view = { ...base, visible: true };
  const push = (key) => { if (M[key]) view.messages.push(M[key]); };
  const action = (id, label, kind = 'secondary') => view.actions.push({ id, label, kind, disabled: view.busy });
  const shown = BUSY.has(op.state) ? (op.history.at(-1)?.[0] ?? S.UNCONFIRMED) : op.state;
  const unresolved = UNRESOLVED.has(shown) || shown === S.SENDING;
  if (unresolved) {
    if (shown === S.PAYLOAD_MISMATCH) push(!op.intent && op.verificationMismatch ? 'verificationMismatch' : 'payloadMismatch');
    else if (shown === S.PROCESSING) push('processing');
    else if (shown === S.RECOVERY_REQUIRED) push(op.note === 'unavailableOwner' ? 'unavailableOwner' : 'recoveryRequired');
    else push('unconfirmed');
    if (op.intent) {
      if (op.note && op.note !== 'unavailableOwner') push(op.note);
    } else {
      // ID-F2: no original values here. Say only what the server proved.
      push('intentUnavailable');
      if (op.note === 'busy' || op.note === 'missing') push(op.note);
      if (op.note === 'unverified') push('unverified');
      else if (op.bound === true) push('verifyReentered');
      else if (shown !== S.RECOVERY_REQUIRED && shown !== S.PROCESSING) push('unboundOptions');
    }
    if (draftDiscarded) push('draftDiscarded');
    else if (draftChanged && op.intent) push('changedDraft');
    if (op.transportNote) push(op.transportNote);
    action('check', 'Check result', 'primary');
    if (op.intent) action('retry', 'Retry original submission');
    // Case B only: re-entered values are verified by the server, never
    // claimed to be the original here.
    else if (host?.serialize && op.bound === true && shown !== S.PROCESSING) action('retry-current', 'Verify re-entered values');
    if (shown !== S.PROCESSING) action('close', 'Cancel original submission');
    if (!draftDiscarded && host?.resetDraft) action('discard', 'Discard draft');
    if (otherHeld) push(owner.unavailable ? 'ownerUnavailable' : 'ownerHeld');
  } else if (otherHeld && TERMINAL.has(shown)) {
    // WP04A-F4: a reviewed other operation is resolved. Its outcome is said
    // as its own; it neither completes nor releases this form. The panel
    // returns to the form's own original by choice, and a separate Page is
    // still only an explicit Create another.
    view.tone = shown === S.REJECTED ? 'error' : 'info';
    if (shown === S.CREATED) {
      view.location = op.outcome?.location ?? null;
      push('otherCreated');
      if (view.location) view.actions.push({ id: 'view', label: 'View result', kind: 'secondary', href: view.location, disabled: false });
    } else if (shown === S.CLOSED) push('otherClosed');
    else if (shown === S.EXPIRED_UNUSED) push('otherExpired');
    else if (shown === S.REJECTED) push('otherRejected');
    else if (shown === S.DELETED_RESULT) push('otherDeleted');
    else push('replacedTimeline');
    push(owner.unavailable ? 'ownerUnavailable' : 'ownerHeld');
    action('acknowledge', "Back to this form's submission", 'primary');
    if (host?.allowCreateAnother) action('create-another', 'Create another');
  } else if (shown === S.CREATED) {
    view.tone = refreshFailed && !draftChanged ? 'warning' : 'success';
    view.location = op.outcome?.location ?? null;
    if (op.outcome?.historical) push('historicalCreated');
    if (op.associated && !op.intent) push('createdAssociated');
    else if (draftChanged) push('createdChanged');
    else if (refreshFailed) push('createdRefreshFailed');
    else push('created');
    if (view.location) view.actions.push({ id: 'view', label: 'View result', kind: 'primary', href: view.location, disabled: false });
    if (draftChanged) {
      if (host?.reviewChanges) action('review', 'Review changes');
      if (host?.resetDraft) action('discard', 'Discard newer changes');
      if (host?.allowCreateAnother) action('create-another', 'Create another');
    } else if (op.associated && !op.intent && host?.allowCreateAnother) {
      // WP04A-F3: a separate Page from this form only by explicit choice.
      action('create-another', 'Create another');
    } else if (refreshFailed && host?.refresh) action('refresh', 'Refresh');
  } else if (shown === S.REJECTED) {
    view.tone = 'error';
    push(op.outcome?.fieldsRetained ? 'rejected' : 'rejectedReplay');
  } else if (shown === S.CLOSED) {
    view.tone = op.inputRefused ? 'error' : 'info';
    push(op.inputRefused ? 'inputRefused' : 'closed');
  } else if (shown === S.EXPIRED_UNUSED) {
    view.tone = 'info';
    push('expired');
  } else if (shown === S.DELETED_RESULT) {
    push('deleted');
    if (owner) push('explicitChoice');
    if (host?.allowCreateAnother) action('create-another', 'Create another');
    if (host?.resetDraft) action('discard', 'Discard draft');
  } else if (shown === S.REPLACED_TIMELINE) {
    push('replacedTimeline');
    if (owner) push('explicitChoice');
    if (host?.allowCreateAnother) action('create-another', 'Create another');
    if (host?.resetDraft) action('discard', 'Discard draft');
  }
  // WP04A-F3/F4: Dismiss is presentation only, so it is never offered while
  // the form's own original holds new creation (created, result deleted,
  // timeline replaced, unavailable): dismissing it would leave an ordinary
  // Create that looks fresh. A reviewed other operation offers the way back
  // to that original instead (above).
  if (op.recovered && TERMINAL.has(shown) && !owner) action('acknowledge', 'Dismiss');
  if (discoveryUnavailable) {
    push('discoveryUnavailableOther');
    view.actions.push({ id: 'discover', label: 'Check for earlier submissions', kind: 'secondary', disabled: false });
  }
  if (candidates.length > 0 || moreCandidates) {
    push('candidatesOther');
    // ID-Notes-F2: beside a settled current operation the others stay
    // selectable here (select needs no unresolved current), so resolving
    // one never hides the rest that still fence a new creation.
    if (TERMINAL.has(shown) && !view.busy) view.candidates = candidates.map((item) => ({ id: item.operationId, label: describeCandidate(item) }));
    if (TERMINAL.has(shown) && discovery?.fenced === true) push('candidatesFenced');
    if (TERMINAL.has(shown) && moreCandidates) view.actions.push({ id: 'more', label: 'Show more', kind: 'secondary', disabled: false });
  }
  if (op.recovered || candidates.length > 0 || moreCandidates) {
    view.actions.push({ id: 'all', label: 'All submissions', kind: 'link', href: recoveryLocation, disabled: false });
  }
  return view;
}

/**
 * Default recovery panel renderer (existing CreatorCrate notice and button
 * styles). `container` is a host-owned element; it is fully redrawn from the
 * view each time, so a replaced host shows the same state.
 */
export function renderCreationRecovery(container, view, onAction) {
  if (!container) return;
  const document = container.ownerDocument;
  // Clicks are delegated, so the newest handler always runs; an unchanged
  // view leaves the DOM alone (a blur-time re-render must never remove the
  // button being clicked).
  container.__creationRecoveryAction = onAction;
  if (!container.__creationRecoveryDelegated) {
    container.__creationRecoveryDelegated = true;
    container.addEventListener('click', (event) => {
      const control = event.target?.closest?.('button[data-creation-action]');
      if (!control || !container.contains(control) || control.disabled) return;
      event.preventDefault();
      container.__creationRecoveryAction?.(control.getAttribute('data-creation-action'));
    });
  }
  const signature = JSON.stringify([view.visible, view.state, view.tone, view.busy, view.messages, view.actions, view.candidates ?? []]);
  if (container.__creationRecoverySignature === signature) return;
  container.__creationRecoverySignature = signature;
  container.replaceChildren();
  container.setAttribute('data-creation-state', view.state);
  if (!view.visible) {
    container.setAttribute('hidden', '');
    container.className = 'creation-recovery-panel';
    // A panel hidden after a busy check must not keep announcing a busy region.
    container.removeAttribute('aria-busy');
    return;
  }
  container.removeAttribute('hidden');
  container.className = `creation-recovery-panel notice notice--${view.tone}`;
  container.setAttribute('aria-busy', view.busy ? 'true' : 'false');
  view.messages.forEach((text, index) => {
    const p = document.createElement('p');
    p.textContent = text;
    p.setAttribute(index === 0 ? 'data-creation-recovery-message' : 'data-creation-recovery-detail', '');
    container.append(p);
  });
  if (Array.isArray(view.candidates) && view.candidates.length > 0) {
    // ID-F2: one row per earlier operation, each its own identity.
    const list = document.createElement('ul');
    list.className = 'creation-recovery-candidates';
    list.setAttribute('data-creation-candidates', '');
    view.candidates.forEach((item) => {
      const li = document.createElement('li');
      li.setAttribute('data-creation-candidate', item.id);
      const label = document.createElement('span');
      label.textContent = item.label;
      const control = document.createElement('button');
      control.type = 'button';
      control.className = 'button button-small button-secondary';
      control.textContent = 'Review';
      control.setAttribute('aria-label', `Review submission: ${item.label}`);
      control.setAttribute('data-creation-action', `select:${item.id}`);
      li.append(label, control);
      list.append(li);
    });
    container.append(list);
  }
  if (view.actions.length > 0) {
    const row = document.createElement('div');
    row.className = 'creation-recovery-actions';
    view.actions.forEach((item) => {
      let control;
      if (item.href) {
        control = document.createElement('a');
        control.href = item.href;
        control.className = item.kind === 'link' ? 'creation-recovery-link' : `button button-small ${item.kind === 'primary' ? 'button-primary' : 'button-secondary'}`;
      } else {
        control = document.createElement('button');
        control.type = 'button';
        control.className = `button button-small ${item.kind === 'primary' ? 'button-primary' : 'button-secondary'}`;
        control.disabled = item.disabled;
      }
      control.textContent = item.label;
      control.setAttribute('data-creation-action', item.id);
      row.append(control);
    });
    container.append(row);
  }
}

/** Run a recovery panel action against a session. */
export function runCreationAction(session, id) {
  switch (id) {
    case 'check': return session.checkResult();
    case 'retry': return session.retryOriginal();
    case 'retry-current': return session.retryWithCurrentDraft();
    case 'close': return session.closeOriginal();
    case 'discard': return session.discardDraft();
    case 'create-another': return session.createAnother();
    case 'refresh': return session.retryRefresh();
    case 'review': return Promise.resolve(session.reviewChanges());
    case 'acknowledge': return Promise.resolve(session.acknowledge());
    case 'more': return session.showMoreCandidates();
    case 'discover': return session.retryDiscovery();
    default:
      if (typeof id === 'string' && /^select:[0-9a-f]{32}$/.test(id)) return session.select(id.slice('select:'.length));
      return Promise.resolve(null);
  }
}
