/**
 * ID-02 — shared creation-operation HTTP contract.
 *
 * Routes (mounted at /creation-operations, behind the ordinary maintenance
 * gate, session resolution, CSRF and requireAuth):
 *   POST /                  issue a ticket for a registered type + scope
 *   GET  /status            authoritative read-only status (ticket in header)
 *   POST /close             atomic fencing (ticket in header or form field)
 *   GET  /                  owner-scoped recovery listing, one bounded page
 *                           per request (`cursor` continues; ID-F2)
 *
 * Plus the presentation helpers domain integrations use for their own keyed
 * creation routes: `runCreationDelivery` and `sendCreationDisposition`.
 * Presentation is kept here; transactional decisions belong to the
 * orchestrator (services/creation-operation-orchestrator.js).
 *
 * Every response is `Cache-Control: no-store`. Tickets are never placed in a
 * URL and never logged; owner identity is derived from the request context
 * (operator username or disabled-mode visitor cookie), never from input.
 */
import express from 'express';
import { readDisabledModeVisitorSecret } from '../middleware/csrf.js';
import {
  CREATION_REPLAYED_HEADER,
  extractCreationTicket,
  separateCreationTransport,
} from '../middleware/creation-operation-transport.js';
import { decodeRecoveryCursor, DEFAULT_RECOVERY_LIMIT } from '../services/creation-operation-orchestrator.js';
import { NativeAuthorityUnavailableError } from '../auth/native-authority.js';

// The connected composition's native creation operations
// (services/native-creation-operations.js), when this graph has them.
function nativeOperations(req) {
  return req.app?.locals?.nativeCreationOperations ?? null;
}

// A native delivery that could not be decided: unavailability is presented
// as the typed contract's; anything else is the application's error.
function nativeFailure(req, res, error, options) {
  if (error instanceof NativeAuthorityUnavailableError) {
    return sendCreationDisposition(req, res, { disposition: 'unavailable' }, options);
  }
  if (typeof req.next === 'function') return req.next(error);
  throw error;
}

const ISSUE_FIELDS = new Set(['operationType', 'scope', '_csrf']);
const RECOVER_FIELDS = new Set(['operationType', 'scope', 'operationId', '_csrf']);
// Native Close may carry the page position it was submitted from (ID-F2).
const RECOVERY_CLOSE_FIELDS = new Set([...RECOVER_FIELDS, 'cursor']);
const OPERATION_ID = /^[0-9a-f]{32}$/;
export const CREATION_RECOVERY_PATH = '/creation-operations/recovery';

// Native recovery page: outcomes a Close can report after its redirect. Each
// is shown only as a notice; the page itself always re-reads the ledger.
const RECOVERY_NOTICES = Object.freeze({
  closed: ['success', 'The submission was cancelled. It will not run, and you can create it again intentionally.'],
  committed: ['info', 'This submission had already been created, so it was not cancelled.'],
  rejected: ['info', 'This submission had already been refused, so nothing was created.'],
  expired: ['info', 'This creation key expired before it was used. Nothing was created.'],
  historical: ['warning', 'The database was restored since this submission. It cannot run again.'],
  'replaced-timeline': ['warning', 'The database was restored since this submission. Its outcome is unknown.'],
  'recovery-required': ['warning', 'This submission needs recovery before it can be cancelled.'],
  processing: ['info', 'This submission is still being processed. Check again shortly.'],
  contention: ['warning', 'CreatorCrate was busy. Nothing was changed; try again.'],
  'outcome-unknown': ['warning', 'The cancellation could not be confirmed. Check again before retrying.'],
  'not-found': ['warning', 'That submission is not available to you.'],
});

/** A cursor query/field value, or null when absent; undefined when invalid. */
function cursorInput(value) {
  if (value === undefined || value === '') return null;
  return typeof value === 'string' && decodeRecoveryCursor(value) ? value : undefined;
}

// Native recovery categories, in the user's terms.
const RECOVERY_CATEGORY_TEXT = Object.freeze({
  'submitted-unresolved': 'Submitted — not confirmed',
  unused: 'Not submitted yet',
  'expired-unused': 'Expired before use',
  committed: 'Created',
  rejected: 'Refused',
  closed: 'Cancelled',
  historical: 'Before a database restore',
});

function isoTime(ms) {
  return Number.isSafeInteger(ms) ? new Date(ms).toISOString() : null;
}

const DISPOSITION_HTTP = Object.freeze({
  issued: [201, null, 'Creation operation issued.'],
  committed: [201, null, 'Created.'],
  rejected: [422, 'CREATION_REJECTED', 'The submission was refused. Correct it and submit again.'],
  closed: [409, 'CREATION_OPERATION_CLOSED', 'This creation was cancelled and will not run.'],
  'payload-mismatch': [409, 'CREATION_PAYLOAD_MISMATCH', 'This creation was already submitted with different content.'],
  // ID-F2: a recovery (verification-only) ticket delivered before anything
  // was bound. Nothing was bound or created; the original may still arrive.
  unverified: [409, 'CREATION_ORIGINAL_UNVERIFIED', 'The original submission has not been received yet, so these values cannot be checked against it. Nothing was created.'],
  'input-invalid': [400, 'CREATION_INPUT_INVALID', 'The submission is malformed.'],
  'ticket-invalid': [400, 'CREATION_KEY_INVALID', 'The creation key is invalid.'],
  'ticket-mismatch': [400, 'CREATION_KEY_MISMATCH', 'The creation key belongs to a different creation.'],
  'not-found': [404, 'CREATION_OPERATION_NOT_FOUND', 'Creation operation not found.'],
  'unsupported-type': [400, 'CREATION_TYPE_UNSUPPORTED', 'This kind of creation is not supported.'],
  'invalid-scope': [400, 'CREATION_SCOPE_INVALID', 'The creation target is invalid.'],
  'invalid-limit': [400, 'CREATION_LIMIT_INVALID', 'The listing limit is invalid.'],
  'invalid-cursor': [400, 'CREATION_CURSOR_INVALID', 'The listing position is invalid.'],
  'scope-not-found': [404, 'CREATION_SCOPE_NOT_FOUND', 'The creation target is not available.'],
  expired: [410, 'CREATION_OPERATION_EXPIRED', 'This creation key expired before it was used. Start again.'],
  missing: [404, 'CREATION_OPERATION_NOT_FOUND', 'Creation operation not found.'],
  // ID-03 correction: an earlier database timeline is gone for writes (410),
  // distinct from expiry by its code. A historical receipt stays readable
  // through status/recover (200); it never authorizes a new write.
  historical: [410, 'CREATION_TIMELINE_REPLACED', 'The database was restored since this creation; it cannot run again.'],
  'replaced-timeline': [410, 'CREATION_TIMELINE_REPLACED', 'The database was restored since this creation; its outcome is unknown.'],
  contention: [503, 'CREATION_BUSY', 'The server is busy. Retry the same submission.'],
  'execution-failed': [500, 'CREATION_NOT_COMMITTED', 'The creation did not complete. Retry the same submission.'],
  'outcome-unknown': [500, 'CREATION_OUTCOME_UNKNOWN', 'The outcome could not be confirmed. Check its status before retrying.'],
  processing: [202, 'CREATION_PROCESSING', 'The creation is still being processed.'],
  'recovery-required': [409, 'CREATION_RECOVERY_REQUIRED', 'This creation needs recovery before it can be cancelled.'],
  'key-required': [428, 'CREATION_KEY_REQUIRED', 'This creation requires a creation key.'],
  // WP04A-F3: exclusive issuance refused because an earlier operation of the
  // same owner, type and scope may still create. Nothing was issued.
  unresolved: [409, 'CREATION_UNRESOLVED', 'An earlier submission here is not resolved yet, so nothing new was started.'],
  unavailable: [503, 'CREATION_OPERATIONS_UNAVAILABLE', 'Creation operations are not available.'],
  'no-owner': [404, 'CREATION_OPERATION_NOT_FOUND', 'Creation operation not found.'],
});

/** Status, code and message of a disposition (shared by every caller). */
export function creationDispositionHttp(disposition, { purpose = 'deliver' } = {}) {
  const kind = disposition.disposition;
  if (purpose === 'status' || purpose === 'list' || purpose === 'recover') {
    const entry = DISPOSITION_HTTP[kind];
    // Status reads report every classification of a verified ticket as 200;
    // only transport, authorization and availability failures are errors.
    if (['ticket-invalid', 'ticket-mismatch', 'not-found', 'no-owner', 'unavailable', 'unsupported-type',
      'invalid-scope', 'invalid-limit', 'invalid-cursor', 'scope-not-found', 'input-invalid'].includes(kind)) {
      return { status: entry[0], code: entry[1], message: entry[2] };
    }
    return { status: 200, code: null, message: null };
  }
  if (kind === 'committed' && disposition.replayed) return { status: 200, code: null, message: 'Already created.' };
  if (purpose === 'close' && kind === 'closed') return { status: 200, code: null, message: 'Creation cancelled.' };
  if (purpose === 'close' && kind === 'rejected') return { status: 200, code: null, message: DISPOSITION_HTTP.rejected[2] };
  const entry = DISPOSITION_HTTP[kind] ?? DISPOSITION_HTTP['outcome-unknown'];
  return { status: entry[0], code: entry[1], message: entry[2] };
}

function publicBody(disposition) {
  // Never echo the ticket except on issuance (its owner's own response).
  const { disposition: kind, retryAfterSeconds: _ra, ...rest } = disposition;
  return { disposition: kind, ...rest };
}

/**
 * Write a disposition as an HTTP response.
 * @param {object} [native] - `{ fallbackLocation?: string, render?: fn }` for
 *   a native form delivery: a successful first creation or replay redirects
 *   (303) to the result's established location (or the fallback when the
 *   original result no longer exists); other outcomes render the domain's
 *   own `render(disposition, { status, code, message })` when given (WP04A-4),
 *   else the error page.
 */
export function sendCreationDisposition(req, res, disposition, { purpose = 'deliver', native = null, presentation = null } = {}) {
  const { status, code, message } = creationDispositionHttp(disposition, { purpose });
  res.set('Cache-Control', 'no-store');
  const replayed = disposition.replayed === true
    && (disposition.disposition === 'committed' || disposition.disposition === 'rejected');
  if (purpose === 'deliver' && replayed) res.set(CREATION_REPLAYED_HEADER, 'true');
  if (disposition.retryAfterSeconds && (status === 503 || status === 202)) res.set('Retry-After', String(disposition.retryAfterSeconds));

  if (native && purpose === 'deliver') {
    if (disposition.disposition === 'committed') {
      const location = disposition.result?.state === 'available' ? disposition.result.location : null;
      const target = location || native.fallbackLocation || null;
      if (target) return res.redirect(303, target);
    }
    // WP04A-4: a domain's own native form may present any other outcome
    // itself (its form rendered again with the draft, field messages and the
    // ticket the outcome allows), with this outcome's status. It never
    // changes the outcome; `undefined` falls back to the error page below.
    if (typeof native.render === 'function') {
      res.status(status);
      const rendered = native.render(disposition, { status, code, message });
      if (rendered !== undefined) return rendered;
    }
    res.status(status);
    return res.render('error.njk', { status, message: message || 'Created.' });
  }

  const body = { status: status >= 400 ? 'error' : 'ok', creation: publicBody(disposition) };
  if (code) body.code = code;
  if (message) body.message = message;
  if (presentation && purpose === 'deliver') Object.assign(body, presentationFields(presentation, disposition));
  return res.status(status).json(body);
}

// ID-04 — a domain route's own JSON presentation of a delivery outcome (for
// example the created Page its existing dialogs read), merged into the shared
// body. It can never replace the typed contract: `status`, `code` and
// `creation` are kept, and a failing presenter only loses its extra fields.
const RESERVED_BODY_FIELDS = new Set(['status', 'code', 'creation']);
function presentationFields(presentation, disposition) {
  let extra;
  try {
    extra = presentation(disposition);
  } catch {
    return {};
  }
  if (!extra || typeof extra !== 'object' || Array.isArray(extra)) return {};
  return Object.fromEntries(Object.entries(extra).filter(([key]) => !RESERVED_BODY_FIELDS.has(key)));
}

/** The request's pseudonymous owner key, or null. */
export function requestCreationOwner(orchestrator, req, res) {
  return orchestrator.resolveOwnerKey({ auth: res.locals.auth, visitorSecret: readDisabledModeVisitorSecret(req) });
}

/**
 * Shared keyed-delivery flow for a domain creation route (compatibility
 * contract). The route supplies its authoritative canonical `scope`, its
 * parsed `input` (already separated from transport fields) and `legacy`, the
 * existing unkeyed behavior. Without a ticket an adapter with
 * `keyEnforcement: 'optional'` runs `legacy()` unchanged; 'required' answers
 * 428. A key is never synthesized for an unkeyed request.
 *
 * ID-04 additions (both optional, presentation-side only): `presentation(d)`
 * returns extra JSON fields for the response (see sendCreationDisposition);
 * `afterDelivery(d)` runs once with the delivery's disposition after the
 * orchestrator returned (after COMMIT), before the response is written — the
 * boundary where a domain records best-effort activity for a first confirmed
 * commit (`committed` with `replayed: false`). Neither can change the
 * outcome: their failures are contained.
 */
export function runCreationDelivery({
  orchestrator, req, res, operationType, scope, input, native = null, legacy, context = {},
  presentation = null, afterDelivery = null,
}) {
  const adapter = orchestrator.getAdapter(operationType);
  const extracted = extractCreationTicket(req);
  if (!extracted.present) {
    if (adapter?.keyEnforcement === 'required') return sendCreationDisposition(req, res, { disposition: 'key-required' }, { native });
    return legacy();
  }
  if (extracted.error) {
    return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: extracted.error }, { native });
  }
  if (!adapter || !orchestrator.isAvailable()) return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native });
  const operations = nativeOperations(req);
  if (operations) {
    const fullContext = { ...context, auth: res.locals.auth };
    return (async () => {
      const { orchestrator: scoped, ownerKey: owner } = await operations.forRequest(req, {
        tickets: [extracted.ticket], fallback: { operationType, scope },
        deliveries: [{ operationType, scope, input, context: fullContext }],
      });
      if (!owner) return sendCreationDisposition(req, res, { disposition: 'no-owner' }, { native });
      const delivered = scoped.deliver({ ticket: extracted.ticket, ownerKey: owner, operationType, scope, input, context: fullContext });
      if (afterDelivery) {
        try {
          afterDelivery(delivered);
        } catch { /* Best-effort work must never change the delivered outcome. */ }
      }
      return sendCreationDisposition(req, res, delivered, { native, presentation });
    })().catch((error) => nativeFailure(req, res, error, { native }));
  }
  const ownerKey = requestCreationOwner(orchestrator, req, res);
  if (!ownerKey) return sendCreationDisposition(req, res, { disposition: 'no-owner' }, { native });
  const disposition = orchestrator.deliver({
    ticket: extracted.ticket, ownerKey, operationType, scope, input, context: { ...context, auth: res.locals.auth },
  });
  if (afterDelivery) {
    try {
      afterDelivery(disposition);
    } catch { /* Best-effort work must never change the delivered outcome. */ }
  }
  return sendCreationDisposition(req, res, disposition, { native, presentation });
}

/**
 * L3-D2 — `runCreationDelivery` for a type the native worker admits and
 * completes (`completion: 'native'`). The transport, ticket, owner and
 * presentation contract are the same; between them the orchestrator only
 * verifies the delivery (no ledger transaction), and `deliverNatively`
 * (`orchestrator.completeNatively`'s `deliver`) awaits the worker's two
 * transactions. Nothing here retries: a keyed delivery whose outcome is
 * unknown is answered as such and may be replayed by its client with the
 * same ticket, which the worker's ledger decides.
 */
export async function runNativeCreationDelivery({
  orchestrator, req, res, operationType, scope, input, deliverNatively, context = {},
  presentation = null, afterDelivery = null,
}) {
  const adapter = orchestrator.getAdapter(operationType);
  const extracted = extractCreationTicket(req);
  if (!extracted.present) {
    return sendCreationDisposition(req, res, { disposition: adapter ? 'key-required' : 'unavailable' });
  }
  if (extracted.error) return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: extracted.error });
  if (!adapter || !orchestrator.isAvailable()) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
  const fullContext = { ...context, auth: res.locals.auth };
  let scoped = orchestrator;
  let ownerKey;
  const operations = nativeOperations(req);
  if (operations) {
    try {
      ({ orchestrator: scoped, ownerKey } = await operations.forRequest(req, {
        tickets: [extracted.ticket], fallback: { operationType, scope },
        deliveries: [{ operationType, scope, input, context: fullContext }],
      }));
    } catch (error) {
      return nativeFailure(req, res, error, {});
    }
  } else {
    ownerKey = requestCreationOwner(orchestrator, req, res);
  }
  if (!ownerKey) return sendCreationDisposition(req, res, { disposition: 'no-owner' });
  const verified = scoped.verifyNativeDelivery({
    ticket: extracted.ticket, ownerKey, operationType, scope, input, context: fullContext,
  });
  // The native delivery is also given the request's exact original ticket:
  // the native owner verifies it again, from this request's own evidence,
  // when the job's specification is authorized, and binds that authority to
  // exactly this creation.
  const ticket = extracted.ticket;
  const disposition = verified.disposition === 'verified'
    ? await scoped.completeNatively(verified.delivery, (delivered) => deliverNatively(delivered, { ticket }))
    : verified;
  if (afterDelivery) {
    try {
      afterDelivery(disposition);
    } catch { /* Best-effort work must never change the delivered outcome. */ }
  }
  return sendCreationDisposition(req, res, disposition, { presentation });
}

/**
 * ID-03 — native create form integration hook. A future server-rendered
 * create form calls this while rendering, so the page already carries its
 * operation identity (hidden `_creationOperation`) before the browser can
 * dispatch anything.
 *
 * Without `resumeOperationId` it issues a fresh, deliver-capable ticket: the
 * form's first submission binds and runs normally (fresh issuance).
 *
 * ID-F2 — with `resumeOperationId` (an operation id from the recovery page or
 * listing — never a ticket) it resumes an *earlier* operation whose original
 * submission this page no longer holds. Only an admitted operation
 * (`accepted`: its payload fingerprint is durably bound) is resumable, and
 * only for verification: the form carries the verification-only recovery
 * ticket, so the server compares what the user re-enters with the bound
 * fingerprint — an exact match completes or replays the original; anything
 * else is refused as payload-mismatch without creating or changing anything,
 * and no new key is minted. An operation that was issued but not admitted is
 * *not* resumable: no record of its content exists, and its original request
 * may still be travelling, so a resumed form must not be able to claim it.
 * The caller shows `{ ok: false, unverifiable: true }` as "the original may
 * still complete" with the recovery page's Check and Cancel. Terminal and
 * non-deliverable operations return their disposition (no ticket).
 *
 * WP04A-F1 — with `exclusive` a fresh ticket is issued only when no earlier
 * operation of the same owner, type and scope is admitted and unresolved or
 * issued and still deliverable (orchestrator.issueExclusive): such an
 * operation's original may still create, so the caller is told
 * `{ ok: false, unresolved: true }` and offers the recovery page instead.
 *
 * @returns {{ ok: true, ticket, operationId, resumed: false, verification: false }
 *   | { ok: true, ticket, operationId, resumed: true, verification: true }
 *   | { ok: false, disposition, unverifiable?: true, unresolved?: true }}
 */
export function prepareNativeCreationForm({
  orchestrator, req, res, operationType, scope, resumeOperationId = null, exclusive = false, context = {},
}) {
  const operations = nativeOperations(req);
  if (operations) {
    return prepareNativeCreationFormNatively({
      operations, orchestrator, req, res, operationType, scope, resumeOperationId, exclusive, context,
    });
  }
  if (!orchestrator.isAvailable() || !orchestrator.getAdapter(operationType)) {
    return { ok: false, disposition: { disposition: 'unavailable' } };
  }
  const ownerKey = requestCreationOwner(orchestrator, req, res);
  if (!ownerKey) return { ok: false, disposition: { disposition: 'no-owner' } };
  const fullContext = { ...context, auth: res.locals.auth };
  res.set('Cache-Control', 'no-store');
  if (resumeOperationId !== null && resumeOperationId !== undefined) {
    const recovered = orchestrator.recover({ ownerKey, operationType, scope, operationId: resumeOperationId, context: fullContext });
    const { recoveryTicket, ...disposition } = recovered;
    if (recoveryTicket && recovered.disposition === 'accepted') {
      return { ok: true, ticket: recoveryTicket, operationId: recovered.operationId, resumed: true, verification: true };
    }
    if (recovered.disposition === 'issued') return { ok: false, disposition, unverifiable: true };
    return { ok: false, disposition };
  }
  // WP04A-F1: `exclusive` issues only while no earlier operation of this
  // owner, type and scope could still create (orchestrator.issueExclusive,
  // one writer transaction); otherwise `{ ok: false, unresolved: true }`.
  const issued = exclusive
    ? orchestrator.issueExclusive({ ownerKey, operationType, scope, context: fullContext })
    : orchestrator.issue({ ownerKey, operationType, scope, context: fullContext });
  if (issued.disposition === 'unresolved') return { ok: false, disposition: issued, unresolved: true };
  if (issued.disposition !== 'issued') return { ok: false, disposition: issued };
  return { ok: true, ticket: issued.ticket, operationId: issued.operationId, resumed: false, verification: false };
}

/**
 * WP04A-F3 — the operation id of a ticket a native form re-renders (verified
 * for this request's owner, the type and scope), or null.
 */
// `prepareNativeCreationForm` in the connected composition. A resume
// (a GET form) is the read-only native `creation_resume`; a fresh form's
// ticket is the native `creation_prepare` of a CSRF-protected POST.
async function prepareNativeCreationFormNatively({
  operations, orchestrator, req, res, operationType, scope, resumeOperationId, exclusive, context,
}) {
  if (!orchestrator.isAvailable() || !orchestrator.getAdapter(operationType)) {
    return { ok: false, disposition: { disposition: 'unavailable' } };
  }
  res.set('Cache-Control', 'no-store');
  const fullContext = { ...context, auth: res.locals.auth };
  try {
    const { orchestrator: scoped, ownerKey } = await operations.forRequest(req);
    if (!ownerKey) return { ok: false, disposition: { disposition: 'no-owner' } };
    if (resumeOperationId !== null && resumeOperationId !== undefined) {
      const recovered = await operations.recover(scoped, ownerKey, {
        operationType, scope, operationId: resumeOperationId, context: fullContext, resume: true,
      });
      const { recoveryTicket, ...disposition } = recovered;
      if (recoveryTicket && recovered.disposition === 'accepted') {
        return { ok: true, ticket: recoveryTicket, operationId: recovered.operationId, resumed: true, verification: true };
      }
      if (recovered.disposition === 'issued') return { ok: false, disposition, unverifiable: true };
      return { ok: false, disposition };
    }
    const issued = await operations.issue(scoped, ownerKey, {
      operationType, scope, context: fullContext, exclusive, prepare: true,
    });
    if (issued.disposition === 'unresolved') return { ok: false, disposition: issued, unresolved: true };
    if (issued.disposition !== 'issued') return { ok: false, disposition: issued };
    return { ok: true, ticket: issued.ticket, operationId: issued.operationId, resumed: false, verification: false };
  } catch (error) {
    if (error instanceof NativeAuthorityUnavailableError) return { ok: false, disposition: { disposition: 'unavailable' } };
    throw error;
  }
}

export function nativeCreationTicketOperationId({ orchestrator, req, res, operationType, scope, ticket }) {
  const operations = nativeOperations(req);
  if (operations) {
    if (!orchestrator.isAvailable() || typeof ticket !== 'string') return Promise.resolve(null);
    return operations.forRequest(req, { tickets: [ticket], fallback: { operationType, scope } }).then(
      ({ orchestrator: scoped, ownerKey }) => (ownerKey ? scoped.ticketOperationId({ ownerKey, operationType, scope, ticket }) : null),
      () => null,
    );
  }
  if (!orchestrator.isAvailable() || typeof ticket !== 'string') return null;
  const ownerKey = requestCreationOwner(orchestrator, req, res);
  if (!ownerKey) return null;
  return orchestrator.ticketOperationId({ ownerKey, operationType, scope, ticket });
}

function recoveryPageLocation(operationType, scope, extra = {}) {
  const query = new URLSearchParams({ operationType, scope, ...extra });
  return `${CREATION_RECOVERY_PATH}?${query.toString()}`;
}

function renderRecoveryError(res, status, message) {
  res.set('Cache-Control', 'no-store');
  return res.status(status).render('error.njk', { status, message });
}

function requireTicketFromHeader(req) {
  // Status is a GET: the ticket must come from the header (never the URL).
  return extractCreationTicket(req, { body: null });
}

/**
 * @param {{ orchestrator: ReturnType<import('../services/creation-operation-orchestrator.js').createCreationOperationOrchestrator> }} deps
 */
export function createCreationOperationsRouter({ orchestrator }) {
  const router = express.Router();

  router.use(async (req, res, next) => {
    res.set('Cache-Control', 'no-store');
    const page = req.path === '/recovery' || req.path === '/recovery/close';
    if (!orchestrator.isAvailable()) {
      if (page) return renderRecoveryError(res, 503, DISPOSITION_HTTP.unavailable[2]);
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { purpose: 'issue' });
    }
    let ownerKey;
    const operations = nativeOperations(req);
    if (operations) {
      // This request's own orchestrator, over its natively derived
      // owner and the verification of the ticket it carries, if any.
      const extracted = extractCreationTicket(req);
      try {
        const scoped = await operations.forRequest(req, {
          tickets: extracted.present && !extracted.error ? [extracted.ticket] : [],
        });
        ownerKey = scoped.ownerKey;
        res.locals.creationOrchestrator = scoped.orchestrator;
      } catch (error) {
        if (error instanceof NativeAuthorityUnavailableError) {
          if (page) return renderRecoveryError(res, 503, DISPOSITION_HTTP.unavailable[2]);
          return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { purpose: 'issue' });
        }
        return next(error);
      }
    } else {
      ownerKey = requestCreationOwner(orchestrator, req, res);
    }
    if (!ownerKey) {
      if (page) return renderRecoveryError(res, 404, DISPOSITION_HTTP['not-found'][2]);
      return sendCreationDisposition(req, res, { disposition: 'no-owner' }, { purpose: 'issue' });
    }
    res.locals.creationOwnerKey = ownerKey;
    return next();
  });

  const context = (res) => ({ auth: res.locals.auth });
  // The orchestrator of this request: its own in the connected composition.
  const scopedOf = (res) => res.locals.creationOrchestrator ?? orchestrator;

  router.post('/', async (req, res, next) => {
    const body = req.body;
    if (!body || typeof body !== 'object' || Array.isArray(body)
      || Object.keys(body).some((key) => !ISSUE_FIELDS.has(key))
      || typeof body.operationType !== 'string' || typeof body.scope !== 'string') {
      return sendCreationDisposition(req, res, { disposition: 'input-invalid' }, { purpose: 'issue' });
    }
    const operations = nativeOperations(req);
    try {
      const disposition = operations
        ? await operations.issue(scopedOf(res), res.locals.creationOwnerKey, {
          operationType: body.operationType, scope: body.scope, context: context(res),
        })
        : orchestrator.issue({
          ownerKey: res.locals.creationOwnerKey, operationType: body.operationType, scope: body.scope, context: context(res),
        });
      return sendCreationDisposition(req, res, disposition, { purpose: 'issue' });
    } catch (error) {
      return nativeFailure(req, res, error, { purpose: 'issue' });
    }
  });

  router.get('/status', (req, res) => {
    const extracted = requireTicketFromHeader(req);
    if (!extracted.present) return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: 'CREATION_KEY_MISSING' }, { purpose: 'status' });
    if (extracted.error) return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: extracted.error }, { purpose: 'status' });
    const disposition = scopedOf(res).status({ ticket: extracted.ticket, ownerKey: res.locals.creationOwnerKey, context: context(res) });
    return sendCreationDisposition(req, res, disposition, { purpose: 'status' });
  });

  router.post('/close', (req, res) => {
    const extracted = extractCreationTicket(req);
    if (!extracted.present) return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: 'CREATION_KEY_MISSING' }, { purpose: 'close' });
    if (extracted.error) return sendCreationDisposition(req, res, { disposition: 'ticket-invalid', code: extracted.error }, { purpose: 'close' });
    const extra = Object.keys(separateCreationTransport(req.body ?? {}) ?? {});
    if (extra.length > 0) return sendCreationDisposition(req, res, { disposition: 'input-invalid' }, { purpose: 'close' });
    const disposition = scopedOf(res).close({ ticket: extracted.ticket, ownerKey: res.locals.creationOwnerKey, context: context(res) });
    return sendCreationDisposition(req, res, disposition, { purpose: 'close' });
  });

  // ID-03 — server-backed recovery of an operation's identity without any
  // browser-held ticket. A CSRF-protected POST with a closed JSON/form schema;
  // the operation id travels in the body, never the URL. Read-only.
  router.post('/recover', async (req, res) => {
    const body = req.body;
    if (!body || typeof body !== 'object' || Array.isArray(body)
      || Object.keys(body).some((key) => !RECOVER_FIELDS.has(key))
      || typeof body.operationType !== 'string' || typeof body.scope !== 'string' || typeof body.operationId !== 'string') {
      return sendCreationDisposition(req, res, { disposition: 'input-invalid' }, { purpose: 'recover' });
    }
    const request = {
      ownerKey: res.locals.creationOwnerKey, operationType: body.operationType, scope: body.scope,
      operationId: body.operationId, context: context(res),
    };
    const operations = nativeOperations(req);
    try {
      // The verification-only ticket is the native creation_recover's.
      const disposition = operations
        ? await operations.recover(scopedOf(res), request.ownerKey, request)
        : orchestrator.recover(request);
      return sendCreationDisposition(req, res, disposition, { purpose: 'recover' });
    } catch (error) {
      return nativeFailure(req, res, error, { purpose: 'recover' });
    }
  });

  // ID-03 — native recovery page (works without JavaScript). Read-only: it
  // lists the owner's operations for one registered type and authorized
  // scope, with their authoritative outcome, authorized result links and a
  // CSRF-protected Close per eligible operation. Tickets never appear.
  // ID-F2: one bounded page per request in traversal order (needs attention
  // first); `cursor` continues, with Next/First page links.
  router.get('/recovery', (req, res) => {
    const { operationType, scope, outcome, operation } = req.query;
    if (typeof operationType !== 'string' || typeof scope !== 'string') {
      return renderRecoveryError(res, 400, DISPOSITION_HTTP['invalid-scope'][2]);
    }
    const cursor = cursorInput(req.query.cursor);
    if (cursor === undefined) return renderRecoveryError(res, 400, DISPOSITION_HTTP['invalid-cursor'][2]);
    const listed = scopedOf(res).list({
      ownerKey: res.locals.creationOwnerKey, operationType, scope, limit: DEFAULT_RECOVERY_LIMIT, cursor, context: context(res),
    });
    if (listed.disposition !== 'listed') {
      const { status, message } = creationDispositionHttp(listed, { purpose: 'list' });
      return renderRecoveryError(res, status, message);
    }
    const target = orchestrator.describeTarget({ operationType, scope: listed.scope, context: context(res) });
    const operations = listed.operations.map((op) => {
      const unresolved = op.currentTimeline && (op.category === 'submitted-unresolved' || op.category === 'unused');
      return {
        ...op,
        categoryText: RECOVERY_CATEGORY_TEXT[op.category] ?? op.category,
        issuedIso: isoTime(op.issuedAt),
        resolvedIso: isoTime(op.resolvedAt),
        unresolved,
        recoveryRequired: op.currentTimeline && op.category === 'submitted-unresolved' && !op.closable,
        // ID-F2: only an admitted operation (bound fingerprint) can be
        // resumed, and only to verify re-entered values. An unused one has
        // no recorded content and its original may still arrive: Check and
        // Cancel only.
        resumeLocation: op.currentTimeline && op.category === 'submitted-unresolved'
          ? orchestrator.nativeFormLocation({ operationType, scope: listed.scope, operationId: op.operationId })
          : null,
      };
    });
    const notice = typeof outcome === 'string' && Object.hasOwn(RECOVERY_NOTICES, outcome)
      ? { tone: RECOVERY_NOTICES[outcome][0], text: RECOVERY_NOTICES[outcome][1],
        operationId: typeof operation === 'string' && OPERATION_ID.test(operation) ? operation : null }
      : null;
    return res.status(200).render('creation-operations/recovery.njk', {
      operationType,
      scope: listed.scope,
      target,
      notice,
      cursor,
      counts: listed.counts,
      needsAttention: operations.filter((op) => op.unresolved),
      settled: operations.filter((op) => !op.unresolved),
      selfLocation: recoveryPageLocation(operationType, listed.scope, cursor ? { cursor } : {}),
      firstLocation: cursor ? recoveryPageLocation(operationType, listed.scope) : null,
      nextLocation: listed.nextCursor ? recoveryPageLocation(operationType, listed.scope, { cursor: listed.nextCursor }) : null,
    });
  });

  // Native Close by operation id (form fields; CSRF via the app middleware).
  // Post/Redirect/Get: the redirect carries only the disposition name, the
  // operation id and the page position, and the page re-reads the
  // authoritative state.
  router.post('/recovery/close', (req, res) => {
    const body = req.body ?? {};
    const { operationType, scope, operationId } = body;
    const cursor = cursorInput(body.cursor);
    if (Object.keys(body).some((key) => !RECOVERY_CLOSE_FIELDS.has(key))
      || typeof operationType !== 'string' || typeof scope !== 'string'
      || typeof operationId !== 'string' || !OPERATION_ID.test(operationId) || cursor === undefined) {
      return renderRecoveryError(res, 400, DISPOSITION_HTTP['input-invalid'][2]);
    }
    const disposition = scopedOf(res).closeById({
      ownerKey: res.locals.creationOwnerKey, operationType, scope, operationId, context: context(res),
    });
    if (['unsupported-type', 'invalid-scope', 'scope-not-found', 'input-invalid'].includes(disposition.disposition)) {
      const { status, message } = creationDispositionHttp(disposition, { purpose: 'close' });
      return renderRecoveryError(res, status, message);
    }
    const outcomeName = Object.hasOwn(RECOVERY_NOTICES, disposition.disposition) ? disposition.disposition : 'outcome-unknown';
    return res.redirect(303, recoveryPageLocation(operationType, scope, {
      ...(cursor ? { cursor } : {}), outcome: outcomeName, operation: operationId,
    }));
  });

  router.get('/', (req, res) => {
    const { operationType, scope, limit } = req.query;
    let parsedLimit = DEFAULT_RECOVERY_LIMIT;
    if (limit !== undefined) parsedLimit = typeof limit === 'string' && /^[1-9][0-9]{0,2}$/.test(limit) ? Number(limit) : -1;
    if (typeof operationType !== 'string' || typeof scope !== 'string') {
      return sendCreationDisposition(req, res, { disposition: 'invalid-scope' }, { purpose: 'list' });
    }
    const cursor = cursorInput(req.query.cursor);
    if (cursor === undefined) return sendCreationDisposition(req, res, { disposition: 'invalid-cursor' }, { purpose: 'list' });
    const disposition = scopedOf(res).list({
      ownerKey: res.locals.creationOwnerKey, operationType, scope, limit: parsedLimit, cursor, context: context(res),
    });
    return sendCreationDisposition(req, res, disposition, { purpose: 'list' });
  });

  return router;
}
