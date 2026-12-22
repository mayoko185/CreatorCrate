// The web frontend's only route to authentication in the Rust-led connected
// composition: every credential check, session, CSRF derivation,
// ownership derivation, creation-ticket verification and request-bound
// authorization is decided by the native authentication owner over the
// host's protocol session (src/native/authentication-client.js). Nothing
// here holds or derives a secret: no pepper, session signing secret,
// session CSRF secret or generic key derivation exists in this process. The
// browser-visible tokens the native owner returns are the only security
// values handled here.
//
// Failure classes. A request the owner answered is an outcome (a session, a
// refusal, a denial). Anything else (no answer, a closed channel, an owner
// that is not ready, a failed service, an uncertain commitment that stays
// uncertain) is infrastructure: `NativeAuthorityUnavailableError`, which
// callers present as unavailability and never as an ordinary refusal or as
// an anonymous visitor. There is no fallback authority.
//
// Admission. The protocol session holds a bounded number of authentication
// requests (the approved allowance: 16 requests, 10 of them credential
// requests); a request beyond it is refused `busy` by the client before
// anything is sent. No allowance covers waiting beyond that bound, so such a
// request is answered at once as retryable busy
// (`NativeAuthorityUnavailableError`, code `busy`): nothing of it is queued,
// timed or retained here, and it is never presented as a refusal. Nothing
// else is serialized.
//
// Retained ownership. A request whose release was not
// confirmed stays accounted by the client until the host's session ends,
// which ends everything the host held for it; it is never released again
// here, and the client's counters are never decremented early. If retained
// ownership alone exhausts the session's admission, the session can never
// serve authentication again: the frontend then ends its session, which
// begins the host's governed retirement of the whole deployment (one
// retirement, the host's RET-01 deadline). Nothing restarts it.

import { authenticationClient } from '../native/authentication-client.js';
import { NODE_COMMUNICATION } from '../native/worker-supervisor.js';

const ALLOWANCE = NODE_COMMUNICATION.authentication;

export class NativeAuthorityUnavailableError extends Error {
  constructor(message, { cause, code = 'authentication_unavailable' } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeAuthorityUnavailableError';
    this.code = code;
  }
}

/**
 * The authentication composition every application graph requires: Core's
 * authority, its host connection and the explicit standing (enabled or
 * disabled) the graph is built for. Nothing stands in for a missing one.
 */
export function requireCoreAuthentication({ nativeAuthority, nativeConnection, nativeAuthEnabled } = {}, caller) {
  if (!nativeAuthority || !nativeConnection || typeof nativeAuthEnabled !== 'boolean') {
    throw new TypeError(
      `${caller} requires the native authentication authority, its host connection and the explicit authentication standing.`,
    );
  }
  return { nativeAuthority, nativeConnection, nativeAuthEnabled };
}

/** True when `error` is the client refusing admission before sending anything. */
function refusedBusy(error) {
  return error?.sent === false && error?.code === 'busy';
}

function unavailable(error, what) {
  if (error instanceof NativeAuthorityUnavailableError) return error;
  return new NativeAuthorityUnavailableError(`${what}: native authentication is unavailable`, {
    cause: error, code: typeof error?.code === 'string' ? error.code : 'authentication_unavailable',
  });
}

// An answered request that did not complete: a failed service, an
// interruption or an outcome the owner could not establish.
function failedOutcome(result, what) {
  const code = result?.error?.code ?? result?.outcome ?? 'failed';
  return new NativeAuthorityUnavailableError(`${what}: the native authentication owner could not complete it (${code})`, { code });
}

const PASSWORD_PROBLEMS = Object.freeze({
  too_short: 'New password must be at least 12 characters.',
  edge_whitespace: 'New password must not start or end with whitespace.',
  mismatch: 'New password and confirmation must match.',
});

export const USERNAME_HELP =
  'Username must be 3-64 characters of lowercase letters, digits, "_", "." or "-", '
  + 'and must not start or end with a separator.';

/** The form errors of an `invalid_new_credentials` refusal. */
export function credentialProblems(refusal) {
  const errors = [];
  if (refusal?.username_invalid === true) errors.push(USERNAME_HELP);
  for (const problem of refusal?.password ?? []) {
    errors.push(PASSWORD_PROBLEMS[problem] ?? 'The new password is not acceptable.');
  }
  return errors;
}

/**
 * @param {object} deps
 * @param {object} deps.connection - the host connection (`connectNativeHost`)
 * @param {object} [deps.client] - its authentication client (tests)
 * @param {(reason: string) => void} [deps.onSessionUnusable] - called once when
 *   retained ownership has exhausted the session's admission
 */
export function createNativeAuthority({
  connection, client = authenticationClient(connection), onSessionUnusable = () => {},
}) {
  let unusable = false;

  function checkExhaustion() {
    if (unusable) return;
    const usage = client.usage();
    if (usage.retained >= ALLOWANCE.requests || usage.retainedCredential >= ALLOWANCE.credentialRequests) {
      unusable = true;
      onSessionUnusable('retained authentication ownership exhausted the session\'s admission');
    }
  }

  // Runs one client request and classifies every non-answer as
  // unavailability. A request the session's bound refuses before sending is
  // answered at once as retryable busy: the client admitted nothing, and
  // nothing of the request is held here afterwards. `request` receives
  // `own(fn)`, which runs the caller's own work inside a held resolution and
  // carries its failure out unclassified.
  async function run(what, request) {
    const box = { failed: false, error: null };
    const own = async (fn) => {
      try {
        return await fn();
      } catch (error) {
        box.failed = true;
        box.error = error;
        return undefined;
      }
    };
    if (unusable) throw new NativeAuthorityUnavailableError(`${what}: the native authentication session is retiring`);
    try {
      const value = await request(own);
      if (box.failed) throw box.error;
      return value;
    } catch (error) {
      if (box.failed && error === box.error) throw error;
      if (!refusedBusy(error)) throw unavailable(error, what);
      checkExhaustion();
      if (unusable) throw unavailable(error, what);
      throw new NativeAuthorityUnavailableError(`${what}: native authentication is busy`, { cause: error, code: 'busy' });
    } finally {
      checkExhaustion();
    }
  }

  // An answered credential or session request: an outcome, or unavailability.
  function finished(result, what) {
    if (result?.outcome === 'failed' || result?.outcome === 'interrupted' || result?.outcome === 'unsupported') {
      throw failedOutcome(result, what);
    }
    return result;
  }

  function fixed(result, what) {
    if (result?.outcome === 'failed' || result?.outcome === 'interrupted') throw failedOutcome(result, what);
    return result;
  }

  const authority = {
    /** `{ enabled, operational }`, the authoritative enablement. */
    async standing() {
      const result = finished(await run('standing', () => client.standing()), 'standing');
      if (result.outcome !== 'standing') throw failedOutcome(result, 'standing');
      return { enabled: result.enabled === true, operational: result.operational === true };
    },

    /** The session `token` names: `{ username, csrfToken, expiresAt }`, or null. */
    async resolveSession(token) {
      const result = finished(await run('session', () => client.lookup({ token })), 'session');
      if (result.outcome === 'no_session') return null;
      if (result.outcome !== 'session') throw failedOutcome(result, 'session');
      return { username: result.operator, csrfToken: result.csrf_token ?? null, expiresAt: result.expires_at };
    },

    /** `{ ok: true, token, expiresAt }`, or `{ ok: false, code, retryAfterMs? }`. */
    async login({ username, password, address }) {
      const result = finished(await run('login', () => client.login({ username, password, address })), 'login');
      if (result.outcome === 'session_issued') return { ok: true, token: result.token, expiresAt: result.expires_at };
      if (result.outcome === 'refused') {
        return { ok: false, code: result.refusal?.code ?? 'login_failed', retryAfterMs: result.refusal?.retry_after_ms };
      }
      if (result.outcome === 'uncertain') return { ok: false, code: 'uncertain' };
      throw failedOutcome(result, 'login');
    },

    /** Revokes the session `token` names: `{ revoked }` (`uncertain` when unconfirmed). */
    async logout(token) {
      const result = finished(await run('logout', () => client.logout({ token })), 'logout');
      if (result.outcome === 'logged_out') return { revoked: result.revoked === true };
      if (result.outcome === 'uncertain') return { revoked: false, uncertain: true };
      throw failedOutcome(result, 'logout');
    },

    /**
     * A transition initiated by the session `token` names (`password_change`,
     * `disable`): `{ outcome: 'committed' | 'refused' | 'uncertain' | 'no_session', refusal? }`.
     * The resolution is held only while the transition is decided.
     */
    async sessionTransition(token, operation, inputs) {
      return run(operation, () => client.withSession({ token }, async (resolved, session) => {
        if (resolved.outcome === 'no_session') return { outcome: 'no_session' };
        if (resolved.outcome !== 'session') throw failedOutcome(resolved, operation);
        const result = operation === 'password_change'
          ? await session.changePassword(inputs)
          : await session.disable(inputs);
        return transitionOutcome(finished(result, operation), operation);
      }));
    },

    /** Enables authentication: `{ outcome, refusal? }` as `sessionTransition`. */
    async enable({ username, password, confirmation }) {
      const result = finished(await run('enable', () => client.enable({ username, password, confirmation })), 'enable');
      return transitionOutcome(result, 'enable');
    },

    /** Anonymous pre-login CSRF: `{ secret?, token, verified? }`. */
    async preLoginCsrf({ cookie, submitted }) {
      const result = fixed(await run('pre-login CSRF', () => client.preLoginCsrf({ cookie, submitted })), 'pre-login CSRF');
      if (result.outcome !== 'csrf') throw failedOutcome(result, 'pre-login CSRF');
      return { secret: result.secret, token: result.token, verified: result.verified };
    },

    /** Disabled-mode visitor CSRF: `{ secret?, token, verified? }`, or null in enabled mode. */
    async visitorCsrf({ visitor, submitted }) {
      const result = fixed(await run('visitor CSRF', () => client.visitorCsrf({ visitor, submitted })), 'visitor CSRF');
      if (result.outcome === 'denied') return null;
      if (result.outcome !== 'csrf') throw failedOutcome(result, 'visitor CSRF');
      return { secret: result.secret, token: result.token, verified: result.verified };
    },

    /** Page deletion Undo owner key of the requester, or null (`denied`). */
    async pageUndoOwner(evidence) {
      const result = fixed(await run('Undo owner', () => client.pageUndo({ ...evidence, step: 'owner' })), 'Undo owner');
      return result.outcome === 'page_undo_owner' ? result.owner_key : null;
    },

    /** The Undo token of `receipt` for its own requester, or null. */
    async pageUndoToken(evidence, receipt) {
      const result = fixed(await run('Undo token', () => client.pageUndo({ ...evidence, step: 'token', receipt })), 'Undo token');
      return result.outcome === 'page_undo_token' ? result.token : null;
    },

    /** Whether `submitted` is the requester's Undo token of `receipt`. */
    async pageUndoVerify(evidence, receipt, submitted) {
      const result = fixed(
        await run('Undo verification', () => client.pageUndo({ ...evidence, step: 'verify', receipt, submitted })),
        'Undo verification',
      );
      return result.outcome === 'page_undo_verified';
    },

    /** `{ ownerKey, installationId }` of the requester, or null. */
    async creationOwner(evidence) {
      const result = fixed(await run('creation owner', () => client.creationOwner(evidence)), 'creation owner');
      if (result.outcome !== 'creation_owner') return null;
      return { ownerKey: result.owner_key, installationId: result.installation_id };
    },

    /**
     * `verifyTicket` for the requester: `{ ok: true, claims }` or
     * `{ ok: false, code }` with a `TICKET_` code; `{ ok: false, owner: false }`
     * when no owner resolves.
     */
    async verifyCreationTicket(evidence, { ticket, operationType, targetScope, purpose, generation }) {
      const result = fixed(await run('ticket verification', () => client.verifyCreationTicket({
        ...evidence, ticket, operationType, targetScope, purpose, generation,
      })), 'ticket verification');
      if (result.outcome === 'ticket_verified') {
        return {
          ok: true,
          claims: Object.freeze({
            version: 1,
            installationId: result.installation_id,
            generation: result.generation,
            operationId: result.operation_id,
            operationType: result.operation_type,
            targetScope: result.target_scope,
            admissionDeadline: result.admission_deadline,
            ownerKey: result.owner_key,
            capability: result.capability,
          }),
        };
      }
      if (result.outcome === 'denied') {
        if (typeof result.code === 'string' && result.code.startsWith('TICKET_')) return { ok: false, code: result.code };
        return { ok: false, owner: false, code: result.code };
      }
      throw failedOutcome(result, 'ticket verification');
    },

    /** `computeFingerprint`: `{ fingerprintVersion, payloadFingerprint }`. */
    async fingerprint(operationType, canonical) {
      const result = fixed(await run('fingerprint', () => client.creationFingerprint({ operationType, canonical })), 'fingerprint');
      if (result.outcome !== 'fingerprint') throw failedOutcome(result, 'fingerprint');
      return { fingerprintVersion: result.version, payloadFingerprint: result.digest };
    },

    /** `fingerprintMatches` against a stored `{ version, digest }`. */
    async fingerprintMatches(operationType, canonical, stored) {
      const result = fixed(
        await run('fingerprint', () => client.creationFingerprint({ operationType, canonical, stored })),
        'fingerprint',
      );
      if (result.outcome === 'fingerprint_match') return result.matches === true;
      if (result.outcome === 'denied') return false;
      throw failedOutcome(result, 'fingerprint');
    },

    /**
     * Revokes every session (the owner's global invalidation):
     * `{ invalidated: true }`, or `{ invalidated: false, uncertain: true }`.
     */
    async invalidateSessions() {
      const result = finished(await run('invalidate', () => client.invalidate()), 'invalidate');
      if (result.outcome === 'invalidated') return { invalidated: true };
      if (result.outcome === 'uncertain') return { invalidated: false, uncertain: true };
      throw failedOutcome(result, 'invalidate');
    },

    /**
     * Resolves the request's own authority for `action` on `target` and calls
     * `use(authority)` while it is held (the members its one protected request
     * carries). Denied: `{ denied: code }` and `use` is not called.
     */
    async withAuthority(evidence, { action, target, creation }, use) {
      return run(action, (own) => client.withAuthority({ ...evidence, action, target, creation }, async (result, held) => {
        if (result.outcome === 'denied') return { denied: result.code ?? 'denied' };
        if (result.outcome !== 'authorized' || held === null) throw failedOutcome(result, action);
        return { value: await own(() => use(held, result)) };
      }));
    },

    /** Observation only. */
    usage() {
      return client.usage();
    },
  };
  return Object.freeze(authority);
}

// A security transition's answer, classified for its caller.
function transitionOutcome(result, operation) {
  const committed = {
    password_change: 'password_changed', enable: 'enabled', disable: 'disabled',
  }[operation];
  if (result.outcome === committed) return { outcome: 'committed' };
  if (result.outcome === 'refused') return { outcome: 'refused', refusal: result.refusal ?? {} };
  if (result.outcome === 'uncertain') return { outcome: 'uncertain' };
  if (result.outcome === 'resolved') {
    if (result.resolution === 'applied') {
      return result.finished?.outcome === committed ? { outcome: 'committed' } : { outcome: 'uncertain' };
    }
    if (result.resolution === 'not_applied') return { outcome: 'not_applied' };
  }
  throw failedOutcome(result, operation);
}

/**
 * The evidence a request carries for the native owner: its session and
 * visitor cookies and its submitted CSRF token, each a string or absent.
 * Read at the moment of use, so a body parsed after session resolution (the
 * multipart routes) still contributes its token.
 */
export function requestEvidence(req, { sessionCookieName, visitorSecret, submittedCsrf }) {
  const session = readCookie(req, sessionCookieName) ?? undefined;
  return {
    session,
    visitor: visitorSecret(req) ?? undefined,
    csrf: submittedCsrf(req),
  };
}

function readCookie(req, name) {
  const header = req.headers.cookie;
  if (!header) return null;
  for (const part of header.split(';')) {
    const idx = part.indexOf('=');
    if (idx === -1) continue;
    if (part.slice(0, idx).trim() !== name) continue;
    const raw = part.slice(idx + 1).trim();
    if (raw.length === 0) return null;
    try {
      return decodeURIComponent(raw);
    } catch {
      return raw;
    }
  }
  return null;
}
