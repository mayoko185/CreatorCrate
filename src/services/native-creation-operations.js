// Native creation operations (NAA-TKT-D01 to D06). The ledger, adapters and transactions stay the
// orchestrator's (services/creation-operation-orchestrator.js); every keyed
// value is the native authentication owner's:
//
// - the request's owner key (`creation_owner`, from its own evidence: the
//   session's operator, or the disabled-mode visitor);
// - each ticket it carries, verified for that owner
//   (`creation_ticket_verify`, recover purpose, against the ticket's own
//   named type and scope; the orchestrator then applies the requested type,
//   scope and admission rules to the verified claims);
// - each payload's keyed fingerprint (`creation_fingerprint`), established
//   before the orchestrator's transactions, which therefore stay synchronous
//   and never wait for IPC;
// - original tickets (`creation_issue`, or `creation_prepare` for a native
//   form's page) and verification-only recovery tickets (`creation_recover`;
//   `creation_resume` for a form resumed by a GET), each issued by one native
//   `creation_ticket` job accepted under the request's own authority and read
//   only by its own delivery owner (src/native/job-delivery.js `issue`). The
//   native job decides eligibility, writes the row (an exclusive check in the
//   same transaction) and signs the ticket of exactly the committed row.
//
// A type whose adapter declares `ledger: 'native'` is the worker's entirely:
// its operations' status, listing and Close are the worker's as well
// (`creation_status`, `creation_list`, `creation_close`), each under the
// request's own authority, which alone derives the owner they are for.
// Nothing of such a type is read or written through this process's database.
//
// Nothing here signs, derives or reconstructs a ticket, and nothing retries
// an issuance: an uncertain commitment or a committed row that could not be
// signed is reported as such (`outcome-unknown`), and the row stays for
// recovery.

import { createNativeRequestCreationService, nativeFingerprintKey } from './creation-operation-service.js';
import {
  CLOSED_BY_OWNER, decodeRecoveryCursor, encodeRecoveryCursor, MAX_RECOVERY_LIMIT, peekTicketTarget,
} from './creation-operation-orchestrator.js';
import { NativeAuthorityUnavailableError } from '../auth/native-authority.js';
import { NativeJobError } from '../native/job-delivery.js';
import { WorkerErrorResponse } from '../native/worker-protocol.js';

const OPERATION_ID = /^[0-9a-f]{32}$/;
// The recovery listing's categories, by what the worker tells of an operation.
const CATEGORIES = Object.freeze({ accepted: 'submitted-unresolved', issued: 'unused', expired: 'expired-unused' });
// Worker refusals of an issuance that change nothing and may be asked again.
const BUSY = new Set(['authentication_busy', 'capacity_reached', 'delivery_capacity', 'native_busy', 'busy']);
// Refusals of the request's own authority: the requester is not (or no
// longer) the owner the issuance would be for.
const AUTHORITY = new Set([
  'unauthenticated', 'session_expired', 'authority_stale', 'csrf_invalid', 'authority_mismatch', 'authority_required',
  'creation_owner_unresolved', 'authorization_consumed',
]);

/**
 * @param {object} deps
 * @param {ReturnType<import('../auth/native-authority.js').createNativeAuthority>} deps.authority
 * @param {object} deps.orchestrator - the graph's orchestrator (over a native request service)
 * @param {object} deps.repository - the graph's creation-operation repository
 * @param {() => object} deps.channel - the host session's job channel
 * @param {(req: object) => object} deps.evidenceOf - the request's native evidence
 * @param {() => number} [deps.now]
 */
export function createNativeCreationOperations({ authority, orchestrator, repository, channel, evidenceOf, now = () => Date.now() }) {
  /**
   * The orchestrator of one request, over its natively established owner,
   * ticket verifications and payload fingerprints: `{ orchestrator, ownerKey }`.
   * `tickets` are the tickets it carries; `fallback` the `{ operationType,
   * scope }` a ticket that names none is checked against (it is then refused
   * as malformed); `deliveries` the `{ operationType, scope, input, context }`
   * it will admit.
   */
  async function forRequest(req, { tickets = [], fallback = null, deliveries = [] } = {}) {
    const evidence = evidenceOf(req);
    const owner = await authority.creationOwner(evidence);
    const ownerKey = owner?.ownerKey ?? null;
    const verifications = new Map();
    const fingerprints = new Map();
    const service = createNativeRequestCreationService({ repository, ownerKey, verifications, fingerprints, now });
    const scoped = orchestrator.forRequest(service);
    if (ownerKey === null) return { orchestrator: scoped, ownerKey };
    for (const ticket of tickets) {
      if (typeof ticket !== 'string' || ticket.length === 0 || verifications.has(ticket)) continue;
      const named = peekTicketTarget(ticket) ?? (fallback && { operationType: fallback.operationType, targetScope: fallback.scope });
      if (!named) continue;
      // eslint-disable-next-line no-await-in-loop
      const verified = await authority.verifyCreationTicket(evidence, {
        ticket, operationType: named.operationType, targetScope: named.targetScope, purpose: 'recover',
      });
      verifications.set(ticket, verified.ok || typeof verified.code === 'string' && verified.code.startsWith('TICKET_')
        ? verified
        : { ok: false, code: 'TICKET_INVALID' });
    }
    for (const delivery of deliveries) {
      const bytes = scoped.canonicalPayloadBytes({ ...delivery, ownerKey });
      if (bytes === null) continue;
      const key = nativeFingerprintKey(delivery.operationType, bytes);
      if (fingerprints.has(key)) continue;
      // eslint-disable-next-line no-await-in-loop
      fingerprints.set(key, await authority.fingerprint(delivery.operationType, bytes));
    }
    return { orchestrator: scoped, ownerKey };
  }

  // A refusal or failure of a native issuance, as a disposition. Nothing was
  // issued, except where the outcome is unknown.
  function failedIssuance(error) {
    if (error instanceof NativeAuthorityUnavailableError) return { disposition: 'unavailable' };
    if (error instanceof WorkerErrorResponse) {
      if (BUSY.has(error.code)) return { disposition: 'contention', retryable: true, retryAfterSeconds: 1 };
      if (AUTHORITY.has(error.code)) return { disposition: 'no-owner' };
      if (error.code === 'unsupported_type') return { disposition: 'unsupported-type' };
      if (error.code === 'invalid_scope') return { disposition: 'invalid-scope' };
      return { disposition: 'unavailable' };
    }
    if (error instanceof NativeJobError) {
      if (error.code === 'native_busy') return { disposition: 'contention', retryable: true, retryAfterSeconds: 1 };
      // Accepted, but its outcome was never retrieved: a row may already be
      // committed, so asking again is not shown as safe before the
      // submission's recovery establishes what it did.
      if (error.code === 'interrupted') return { disposition: 'outcome-unknown' };
      return { disposition: 'unavailable' };
    }
    throw error;
  }

  /**
   * An original ticket for `operationType` and `scope`, issued natively after
   * the orchestrator's own checks: `prepare` for a native form's page
   * (`creation_prepare`), otherwise `creation_issue`; `exclusive` (or the
   * type's own policy) withholds issuance while an earlier operation here may
   * still create. Resolves with a typed disposition.
   */
  async function issue(scoped, ownerKey, { operationType, scope, context, exclusive = false, prepare = false }) {
    const checked = scoped.issuancePreflight({ ownerKey, operationType, scope, context, exclusive });
    if (!checked.ok) return checked;
    let outcome;
    try {
      outcome = await channel().issue(prepare ? 'creation_prepare' : 'creation_issue', {
        operationType, scope: checked.scope, issuance: checked.exclusive ? 'exclusive' : 'ordinary',
      });
    } catch (error) {
      return failedIssuance(error);
    }
    switch (outcome.disposition) {
      case 'issued':
        if (typeof outcome.ticket !== 'string' || outcome.capability !== 'deliver') return { disposition: 'outcome-unknown', retryable: true };
        return scoped.issuedDisposition({
          adapter: checked.adapter,
          operationType,
          scope: checked.scope,
          issued: {
            operationId: outcome.operation_id,
            ticket: outcome.ticket,
            issuedAt: outcome.issued_at,
            admissionDeadline: outcome.admission_deadline,
          },
        });
      case 'unresolved':
        return {
          disposition: 'unresolved', operationType, scope: checked.scope,
          counts: { accepted: outcome.counts?.accepted ?? 0, unused: outcome.counts?.unused ?? 0 },
        };
      case 'scope-not-found':
      case 'not-found':
        return { disposition: outcome.disposition };
      // An uncertain commitment, or a committed row whose ticket could not be
      // signed: never issued again here; the row stays for recovery.
      case 'outcome-unknown':
      case 'committed-unsigned':
        return { disposition: 'outcome-unknown', retryable: true };
      default:
        // Failed or refused before any commitment: nothing was issued.
        return { disposition: 'unavailable' };
    }
  }

  // ── The worker's own ledger (`ledger: 'native'`) ──────────────────────

  const READ = { pollMs: 2 };

  function namedOf(operationType, scope, more = {}) {
    return { operation_type: operationType, scope, ...more };
  }

  // An operation as the worker tells it, as the disposition a status read of
  // the orchestrator's own ledger gives.
  const standingDisposition = async (scoped, adapter, scope, standing) => (
    scoped.completeStoredResults(adapter, receiptDisposition(scoped, adapter, scope, standing))
  );

  function receiptDisposition(scoped, adapter, scope, standing) {
    const base = { operationId: standing.operation_id, operationType: adapter.operationType, scope };
    const result = () => scoped.presentStoredResult(adapter, standing.result);
    switch (standing.disposition) {
      case 'issued': return { ...base, disposition: 'issued', executable: true, admissionDeadline: standing.admission_deadline };
      case 'accepted': return { ...base, disposition: 'accepted', executable: true, outcomeKnown: false, retryable: true };
      case 'expired': return { ...base, disposition: 'expired', executable: false };
      case 'historical':
        return {
          ...base, disposition: 'historical', executable: false, state: standing.state, outcomeCode: standing.outcome_code, result: result(),
        };
      case 'committed': return { ...base, disposition: 'committed', replayed: true, result: result() };
      case 'rejected':
        return {
          ...base, disposition: 'rejected', replayed: true, outcomeCode: standing.outcome_code,
          message: adapter.describeRefusal?.(standing.outcome_code)?.message ?? null, fields: null, fieldsRetained: false,
        };
      default: return { ...base, disposition: 'closed', replayed: true, outcomeCode: standing.outcome_code };
    }
  }

  // A verified ticket without a row: of an earlier database, expired and
  // cleaned up, or never to run.
  function absentDisposition(claims, generation) {
    const base = { operationId: claims.operationId, operationType: claims.operationType, scope: claims.targetScope };
    if (claims.generation !== generation) return { ...base, disposition: 'replaced-timeline', executable: false, outcomeKnown: false };
    return { ...base, disposition: now() >= claims.admissionDeadline ? 'expired' : 'missing', executable: false };
  }

  // A read of the worker's ledger; a refusal or failure as a disposition.
  async function readLedger(type, fields) {
    try {
      return await channel().read(type, fields, READ);
    } catch (error) {
      const failed = failedIssuance(error);
      return { failed: failed.disposition === 'contention' ? { disposition: 'unavailable' } : failed };
    }
  }

  const standingOf = (operationType, scope, operationId) => (
    readLedger('creation_status', namedOf(operationType, scope, { operation_id: operationId }))
  );

  /** The orchestrator's `status`: what the ticket `request` carries became. */
  async function status(scoped, request) {
    const found = scoped.ticketClaims(request);
    if (!found.claims) return found;
    const { adapter, claims } = found;
    if (adapter.ledger !== 'native') return scoped.status(request);
    const { failed, standing, generation } = await standingOf(adapter.operationType, claims.targetScope, claims.operationId);
    if (failed) return failed;
    return standing ? standingDisposition(scoped, adapter, claims.targetScope, standing) : absentDisposition(claims, generation);
  }

  // Closes the owner's operation; `absent` gives the disposition of one that
  // is not there.
  async function closeStored(scoped, adapter, scope, operationId, absent) {
    const base = { operationId, operationType: adapter.operationType, scope };
    let closing;
    try {
      closing = await channel().issue('creation_close', { operationType: adapter.operationType, scope, operationId });
    } catch (error) {
      const failed = failedIssuance(error);
      return failed.disposition === 'contention' || failed.disposition === 'outcome-unknown' ? { ...base, retryable: true, ...failed } : failed;
    }
    const { outcome, standing, recovered } = closing;
    // Found closed after an attempt whose confirmation was lost: this request's
    // own closing, unless the operation was closed for another reason.
    if (outcome === 'closed' || (recovered && standing?.disposition === 'closed' && standing.outcome_code === CLOSED_BY_OWNER)) {
      return { ...base, disposition: 'closed', replayed: false, outcomeCode: CLOSED_BY_OWNER };
    }
    if (outcome === 'unchanged') return standing ? standingDisposition(scoped, adapter, scope, standing) : absent();
    // Nothing was written, or it cannot be told whether anything was.
    if (outcome === 'failed') return { ...base, disposition: 'contention', retryable: true, retryAfterSeconds: 1 };
    return { ...base, disposition: 'outcome-unknown', retryable: true };
  }

  /** The orchestrator's `close`, by the ticket the request carries. */
  async function close(scoped, request) {
    const found = scoped.ticketClaims(request);
    if (!found.claims) return found;
    const { adapter, claims } = found;
    if (adapter.ledger !== 'native') return scoped.close(request);
    const { failed, generation } = await standingOf(adapter.operationType, claims.targetScope, claims.operationId);
    if (failed) return failed;
    return closeStored(scoped, adapter, claims.targetScope, claims.operationId, () => absentDisposition(claims, generation));
  }

  /** The orchestrator's `closeById`, by the owner's operation id. */
  async function closeById(scoped, request) {
    const target = scoped.operationTarget(request);
    if (!target.adapter) return target;
    if (target.adapter.ledger !== 'native') return scoped.closeById(request);
    if (!OPERATION_ID.test(request.operationId)) return { disposition: 'input-invalid' };
    return closeStored(scoped, target.adapter, target.scope, request.operationId, () => ({ disposition: 'not-found' }));
  }

  /** The orchestrator's `list`: one page of the owner's operations of one type and scope. */
  async function list(scoped, request) {
    const target = scoped.operationTarget(request);
    if (!target.adapter) return target;
    const { adapter, scope } = target;
    if (adapter.ledger !== 'native') return scoped.list(request);
    const { limit, cursor = null } = request;
    if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_RECOVERY_LIMIT) return { disposition: 'invalid-limit' };
    const after = cursor === null ? null : decodeRecoveryCursor(cursor);
    if (cursor !== null && !after) return { disposition: 'invalid-cursor' };
    const page = await readLedger('creation_list', namedOf(adapter.operationType, scope, {
      limit, after: after && { rank: after.rank, issued_at: after.issuedAt, operation_id: after.operationId },
    }));
    if (page.failed) return page.failed;
    const operations = page.operations.map((standing) => {
      const category = CATEGORIES[standing.disposition] ?? standing.disposition;
      return {
        operationId: standing.operation_id,
        operationType: adapter.operationType,
        scope,
        state: standing.state,
        currentTimeline: standing.current_timeline,
        issuedAt: standing.issued_at,
        admissionDeadline: standing.admission_deadline,
        acceptedAt: standing.accepted_at,
        resolvedAt: standing.resolved_at,
        outcomeCode: standing.outcome_code,
        category,
        rank: standing.rank,
        closable: category === 'unused' || category === 'submitted-unresolved',
        result: scoped.presentStoredResult(adapter, standing.result),
      };
    });
    await scoped.completeStoredResults(adapter, operations);
    const last = page.more ? operations.at(-1) : null;
    return {
      disposition: 'listed',
      operationType: adapter.operationType,
      scope,
      operations,
      nextCursor: last && encodeRecoveryCursor({ rank: last.rank, issuedAt: last.issuedAt, operationId: last.operationId }),
      counts: { accepted: page.counts.accepted, unused: page.counts.unused },
      unresolvedCount: page.counts.accepted,
    };
  }

  // The orchestrator's `recoveryStatus`.
  async function recoveryStatus(scoped, request) {
    const target = scoped.operationTarget(request);
    if (!target.adapter) return target;
    if (target.adapter.ledger !== 'native') return scoped.recoveryStatus(request);
    if (!OPERATION_ID.test(request.operationId)) return { disposition: 'input-invalid' };
    const { failed, standing } = await standingOf(target.adapter.operationType, target.scope, request.operationId);
    if (failed) return failed;
    if (!standing) return { disposition: 'not-found' };
    const disposition = await standingDisposition(scoped, target.adapter, target.scope, standing);
    return { disposition, deliverable: ['issued', 'accepted'].includes(disposition.disposition), scope: target.scope };
  }

  /**
   * Recovery (or, with `resume`, a GET form's read-only resumption): the
   * owned operation's authoritative status, with a verification-only ticket
   * issued natively while it is deliverable. A resumed form gets one only for
   * an admitted operation (an unused one cannot be verified).
   */
  async function recover(scoped, ownerKey, { operationType, scope, operationId, context, resume = false }) {
    const found = await recoveryStatus(scoped, { ownerKey, operationType, scope, operationId, context });
    if (typeof found.disposition === 'string') return found;
    const { disposition } = found;
    if (!found.deliverable) return disposition;
    if (resume && disposition.disposition !== 'accepted') return disposition;
    let outcome;
    try {
      outcome = await channel().issue(resume ? 'creation_resume' : 'creation_recover', {
        operationType, scope: found.scope, operationId,
      });
    } catch (error) {
      const failed = failedIssuance(error);
      return failed.disposition === 'no-owner' ? { disposition: 'not-found' } : failed;
    }
    if (outcome.disposition !== 'issued' || typeof outcome.ticket !== 'string' || outcome.capability !== 'verify') {
      return disposition;
    }
    return { ...disposition, bound: disposition.disposition === 'accepted', recoveryTicket: outcome.ticket };
  }

  return Object.freeze({ forRequest, issue, recover, status, close, closeById, list });
}
