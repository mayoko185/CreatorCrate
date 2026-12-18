// Creation operations of the Rust-led connected composition
// (NAA-TKT-D01 to D06). The ledger, adapters and transactions stay the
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
// Nothing here signs, derives or reconstructs a ticket, and nothing retries
// an issuance: an uncertain commitment or a committed row that could not be
// signed is reported as such (`outcome-unknown`), and the row stays for
// recovery.

import { createNativeRequestCreationService, nativeFingerprintKey } from './creation-operation-service.js';
import { peekTicketTarget } from './creation-operation-orchestrator.js';
import { NativeAuthorityUnavailableError } from '../auth/native-authority.js';
import { NativeJobError } from '../native/job-delivery.js';
import { WorkerErrorResponse } from '../native/worker-protocol.js';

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
   * still create. Resolves with `issue`'s dispositions.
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

  /**
   * `recover` (or, with `resume`, a GET form's read-only resumption): the
   * owned operation's authoritative status, with a verification-only ticket
   * issued natively while it is deliverable. A resumed form gets one only for
   * an admitted operation (an unused one cannot be verified).
   */
  async function recover(scoped, ownerKey, { operationType, scope, operationId, context, resume = false }) {
    const status = scoped.recoveryStatus({ ownerKey, operationType, scope, operationId, context });
    if (typeof status.disposition === 'string') return status;
    const { disposition } = status;
    if (!status.deliverable) return disposition;
    if (resume && disposition.disposition !== 'accepted') return disposition;
    let outcome;
    try {
      outcome = await channel().issue(resume ? 'creation_resume' : 'creation_recover', {
        operationType, scope: status.scope, operationId,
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

  return Object.freeze({ forRequest, issue, recover });
}
