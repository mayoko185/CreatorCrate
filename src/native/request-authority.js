// Request-bound native authority of the connected composition. Each
// protected native request a web request causes is
// accepted only under its own authorization, resolved by the native owner
// from that web request's own evidence (its cookies and submitted CSRF
// token) for exactly that request's action and target, and consumed by its
// acceptance. Nothing here grants anything: a request's earlier middleware
// success is never reused as authority, and no identity, ownership or
// authorization is asserted by this process.
//
// The web request that starts native work is carried in the async context
// of everything it causes (`runWithRequestAuthority`), so the job channel
// (src/native/job-delivery.js) resolves a fresh authorization for each
// protected request at the moment it is sent. Work with no web request
// behind it carries none, and the worker refuses its protected requests;
// control of accepted work presented with its delivery owner (status,
// result retrieval, release) needs no authorization at all.

import { AsyncLocalStorage } from 'node:async_hooks';
import { CATALOGUE_REQUESTS, CREATION_READS, HELPER_CHANGE, ISSUANCE_REQUESTS, WorkerErrorResponse } from './worker-protocol.js';

const store = new AsyncLocalStorage();

/** Runs `fn` with `authorize` as the authority of the native work it causes. */
export function runWithRequestAuthority(authorize, fn) {
  return store.run(authorize, fn);
}

/** The authorizer of the web request whose async context this is, or null. */
export function currentRequestAuthority() {
  return store.getStore() ?? null;
}

/**
 * The protected action a request type is accepted under, mirroring the
 * worker's `authority_needed`, or null when it needs none: a status query,
 * status or result read presenting its delivery owner is control of
 * accepted work; only the authorizing `job_proceed` page accepts.
 */
export function authorityAction(type, fields = {}, owner = undefined) {
  switch (type) {
    case 'job_proceed': return fields.proceed === true ? 'job_proceed' : null;
    case 'job_query':
    case 'job_status':
    case 'result_read':
      return owner === undefined ? type : null;
    case 'job_submit':
    case 'job_cancel':
    case 'report_read':
    case 'report_release':
    case 'recovery_view':
    case 'recovery_obligations':
    case 'recovery_result':
    case 'backup_list':
    case 'backup_inspect':
    case HELPER_CHANGE:
      return type;
    default:
      return ISSUANCE_REQUESTS.has(type) || CATALOGUE_REQUESTS.has(type) || CREATION_READS.has(type) ? type : null;
  }
}

/** The target an authorization for `action` binds, as the request names it. */
export function authorityTarget(action, fields = {}) {
  switch (action) {
    case 'job_submit':
      return { submission: fields.submission, kind: fields.job?.kind, project: fields.job?.project };
    case 'job_cancel':
    case 'job_proceed':
    case 'job_query':
    case 'job_status':
      return { job: fields.job_id };
    case 'result_read':
    case 'report_read':
    case 'report_release':
      return { job: fields.job_id, resultSession: fields.result?.session };
    case 'recovery_result':
      return fields.job_id === undefined ? {} : { job: fields.job_id };
    case 'recovery_view':
    case 'recovery_obligations':
    case 'backup_list':
    case 'backup_inspect':
      return {};
    case HELPER_CHANGE:
      return { submission: fields.submission, kind: fields.change, project: fields.session };
    default:
      // A catalogue or helper's read: its name and what it is about.
      if (CATALOGUE_REQUESTS.has(action)) return { kind: fields.read, project: fields.subject };
      // About its owner's creations: a read has no submission, and only an
      // original issuance its kind.
      return {
        submission: fields.submission,
        operationType: fields.operation_type,
        scope: fields.scope,
        issuance: fields.issuance,
        operation: fields.operation_id,
      };
  }
}

// Refusals of a request's own authority, by the owner that resolves it or by
// the worker the request is presented to. They say nothing of what was asked.
const AUTHORITY_REFUSALS = new Set([
  'unauthenticated', 'session_expired', 'csrf_invalid', 'authority_stale', 'authority_required', 'authority_mismatch',
  'authorization_consumed', 'denied', 'capability_invalid',
]);

/** Whether `err` refuses the authority of the request, not what it asked for. */
export function refusesAuthority(err) {
  return err instanceof WorkerErrorResponse && AUTHORITY_REFUSALS.has(err.code);
}

/**
 * The authorizer of one web request over the native owner
 * (auth/native-authority.js): `(action, target, send, creation?) => Promise`,
 * where `send({ authority, authority_owner })` sends the protected request
 * while its authorization is held. `creation` (`{ ticket, operationType,
 * targetScope, displayName, directorySlug }`), only for an authorizing
 * `job_proceed` page, is the keyed creation the owner verifies from this
 * request's own evidence and binds the authority to. A denial is presented
 * as the worker's own refusal of a request without valid authority: nothing
 * was sent.
 */
export function requestAuthorizer(authority, evidenceOf) {
  return async (action, target, send, creation) => {
    const request = creation === undefined ? { action, target } : { action, target, creation };
    const outcome = await authority.withAuthority(evidenceOf(), request, (held) => send(held));
    if (outcome.denied !== undefined) {
      throw new WorkerErrorResponse({
        code: outcome.denied,
        message: `the request's own authority does not admit "${action}"`,
        id: null,
      });
    }
    return outcome.value;
  };
}
