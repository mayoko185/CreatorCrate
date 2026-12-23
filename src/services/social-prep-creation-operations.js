/**
 * Production Social Preparation creation adapters for the shared
 * idempotent creation foundation (creation-operation-orchestrator.js).
 *
 *   releases.social-prep.activate   POST /releases/:id/social-prep/activate
 *   releases.social-prep.reissue    POST /releases/:id/social-prep/reissue
 *
 * Scope: `releases/<id>/social-prep`, the one Release whose preparation the
 * attempt belongs to. Key enforcement is `required`: every maintained
 * browser caller sends a ticket, and an unkeyed request is refused
 * (`key-required`) before anything is read or written.
 *
 * Canonical intent (fingerprint):
 *   activate — the requested platform set (absent = every retryable target,
 *              distinct from any explicit list; duplicates and order do not
 *              change what the service targets, so neither changes identity)
 *              and the reprepare flag (absent = false).
 *   reissue  — the exact session id being replaced.
 * The Release is bound by the scope. Excluded: transport (CSRF, ticket) and
 * the server-generated launch digest and expiry, which differ on every
 * delivery and must never decide identity. Refused before admission
 * (`input-invalid`, ticket unused): anything the existing route rejects as
 * malformed input.
 *
 * Execution: `create` builds the existing Social Preparation service and its
 * repositories over the transaction-scoped write handle of that one call
 * (never the app-graph service), so the session, its asset snapshot, the
 * platform reassignment (and, for reissue, the expiry of the replaced
 * session), the stable result identity (social_prep_creation_operations) and
 * the committed receipt commit in the orchestrator's completion transaction
 * together. Every eligibility, ownership, expiry and single-use rule is the
 * service's own; its refusals become definitive rejected receipts with
 * nothing written.
 *
 * Launch secrets: the session stores only the digest of the launch intent the
 * route generated for this delivery. The raw intent never enters the intent
 * snapshot, the receipt or the identity row, and `resolveResult` exposes no
 * digest. Only the delivery whose own digest was executed (a first commit,
 * `replayed: false`) can return the launch URI; a replay identifies the same
 * attempt without minting a successor or another capability. A fresh launch
 * for an unredeemed attempt is an explicit reissue under its own ticket.
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAppMetaRepository } from '../data/app-meta-repository.js';
import { createReleaseRepository } from '../data/release-repository.js';
import { createSocialPrepRepository, formatSocialPrepTimestamp } from '../data/social-prep-repository.js';
import {
  createSocialPrepCreationIdentityRecorder,
  createSocialPrepCreationResultReader,
} from '../data/social-prep-creation-identity.js';
import { createSocialPrepService, SocialPrepServiceError } from './social-prep-service.js';
import { createSocialPrepSettingsService } from './social-prep-settings-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const SOCIAL_PREP_ACTIVATE_OPERATION = 'releases.social-prep.activate';
export const SOCIAL_PREP_REISSUE_OPERATION = 'releases.social-prep.reissue';
/** Result reference kind: `{ kind, id: identity row id, key: operation id }`. */
export const SOCIAL_PREP_ATTEMPT_RESULT_KIND = 'social_prep_attempt';

const SCOPE = /^releases\/([1-9][0-9]{0,15})\/social-prep$/;
const MAX_SESSION_ID_LENGTH = 128;
const MAX_PLATFORMS = 32;
const MAX_PLATFORM_LENGTH = 64;
const DIGEST = /^[0-9a-f]{64}$/;
const TIMESTAMP = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/;

/** The canonical scope of one Release's Social Preparation, or null. */
export function socialPrepCreationScope(releaseId) {
  return Number.isSafeInteger(releaseId) && releaseId > 0 ? `releases/${releaseId}/social-prep` : null;
}

function releaseIdOf(scope) {
  const match = typeof scope === 'string' ? SCOPE.exec(scope) : null;
  const id = match ? Number(match[1]) : NaN;
  return Number.isSafeInteger(id) && id > 0 ? id : null;
}

/**
 * Versioned by name: a released code never changes meaning. Each is the
 * upper-case form of the SocialPrepServiceError code it records.
 */
export const SOCIAL_PREP_CREATION_REFUSALS = Object.freeze({
  SOCIAL_PREP_DISABLED: 'Social Preparation is turned off.',
  VALIDATION_FAILED: 'This Release cannot be prepared yet.',
  ATTEMPT_IN_PROGRESS: 'A preparation attempt for this Release is already in progress.',
  UNKNOWN_PLATFORM: 'A requested platform is not configured for Social Preparation.',
  PLATFORM_NOT_PREPARED: 'A requested platform has not been prepared, so it cannot be prepared again.',
  REPREPARE_REQUIRED: 'A requested platform is already prepared; prepare it again explicitly.',
  NOTHING_RETRYABLE: 'No platform of this Release is waiting for preparation.',
  ATTEMPT_NOT_REISSUABLE: 'That preparation attempt can no longer be reissued.',
});

/** Public (route) form of a refusal code: the service's own lower-case code. */
export function socialPrepRefusalErrorCode(outcomeCode) {
  return Object.hasOwn(SOCIAL_PREP_CREATION_REFUSALS, outcomeCode) ? outcomeCode.toLowerCase() : null;
}

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(code) {
  // Field feedback carries the existing route's issue code, so a keyed
  // refusal can present the same `issues` an unkeyed one does.
  return new CreationInputError('The submission is malformed.', { fields: { [code]: 'blocking' } });
}

// The launch digest and expiry are generated by the route for this delivery
// and never fingerprinted.
function readLaunch(launch) {
  if (!launch || typeof launch !== 'object' || Array.isArray(launch)
    || typeof launch.intentHash !== 'string' || !DIGEST.test(launch.intentHash)
    || typeof launch.expiresAt !== 'string' || !TIMESTAMP.test(launch.expiresAt)) {
    throw new TypeError('Social Preparation creation requires a server-generated launch digest and expiry.');
  }
  return { intentHash: launch.intentHash, expiresAt: launch.expiresAt };
}

function requestBody(input) {
  if (!input || typeof input !== 'object' || Array.isArray(input)) throw new TypeError('Social Preparation creation input is malformed.');
  return input.request;
}

function canonicalizeActivation(input) {
  const launch = readLaunch(input?.launch);
  const body = requestBody(input) ?? {};
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw malformed('invalid_input');
  if (Object.keys(body).some((key) => key !== 'platforms' && key !== 'reprepare')) throw malformed('invalid_input');
  if (body.platforms !== undefined && (!Array.isArray(body.platforms) || body.platforms.some((platform) => typeof platform !== 'string'))) {
    throw malformed('invalid_platforms');
  }
  if (body.reprepare !== undefined && typeof body.reprepare !== 'boolean') throw malformed('invalid_reprepare');
  let platforms = null;
  if (body.platforms !== undefined) {
    if (body.platforms.length > MAX_PLATFORMS
      || body.platforms.some((platform) => platform.length > MAX_PLATFORM_LENGTH || !platform.isWellFormed())) {
      throw malformed('invalid_platforms');
    }
    platforms = [...new Set(body.platforms)].sort();
  }
  const reprepare = body.reprepare ?? false;
  return {
    intent: { platforms, reprepare, ...launch },
    fingerprintFields: [
      ['platforms', platforms === null ? null : { set: platforms }],
      ['reprepare', reprepare],
    ],
  };
}

function canonicalizeReissue(input) {
  const launch = readLaunch(input?.launch);
  const body = requestBody(input);
  if (!body || typeof body !== 'object' || Array.isArray(body)
    || Object.keys(body).length !== 1 || typeof body.sessionId !== 'string' || body.sessionId.length === 0
    || body.sessionId.length > MAX_SESSION_ID_LENGTH || !body.sessionId.isWellFormed()) {
    throw malformed('invalid_input');
  }
  return {
    intent: { sessionId: body.sessionId, ...launch },
    fingerprintFields: [['session', body.sessionId]],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

function refusalOf(error) {
  if (!(error instanceof SocialPrepServiceError)) return null;
  const code = error.code.toUpperCase();
  if (!Object.hasOwn(SOCIAL_PREP_CREATION_REFUSALS, code)) return null;
  const fields = Array.isArray(error.issues)
    ? Object.fromEntries(error.issues
      .filter((issue) => typeof issue?.code === 'string')
      .map((issue) => [issue.code, typeof issue.severity === 'string' ? issue.severity : 'blocking']))
    : null;
  return new CreationRefusal(code, { fields, message: SOCIAL_PREP_CREATION_REFUSALS[code] });
}

/**
 * @param {object} [deps]
 * @param {() => Date} [deps.now] - the Social Preparation clock (the same one
 *   the app-graph service uses), so keyed and unkeyed attempts agree on
 *   expiry and staleness.
 * @param {object|null} [deps.nativePendingPaths] - the app-graph service's
 *   native pending-path protection. It reads through the application's own
 *   connection, which the completion transaction runs on, so a keyed attempt
 *   is checked in the transaction that records its snapshot.
 */
export function createSocialPrepCreationAdapters({ now = () => new Date(), nativePendingPaths = null } = {}) {
  function serviceOver(db) {
    return createSocialPrepService({
      db,
      socialPrepRepository: createSocialPrepRepository(db),
      socialPrepSettingsService: createSocialPrepSettingsService({ appMetaRepository: createAppMetaRepository(db) }),
      releaseService: { repository: createReleaseRepository(db) },
      now,
      nativePendingPaths,
    });
  }

  function execute({ db, scope, operationId }, run) {
    const releaseId = releaseIdOf(scope);
    if (releaseId === null) throw new Error('Social Preparation creation scope is invalid.');
    let attempt;
    try {
      attempt = run(serviceOver(db), releaseId);
    } catch (error) {
      const refusal = refusalOf(error);
      if (refusal) throw refusal;
      throw error;
    }
    const id = createSocialPrepCreationIdentityRecorder(db).record(attempt.session.id, operationId, attempt.platforms);
    return { resultRefs: [{ kind: SOCIAL_PREP_ATTEMPT_RESULT_KIND, id, key: operationId }] };
  }

  // A committed receipt resolves to its attempt only while the identity row
  // pairs the referenced id with the receipt's own operation id, the session
  // still exists and it belongs to the scope's Release. The answer names the
  // attempt and its current state; it never carries a launch secret or digest.
  function resolveAttempt({ db, resultRefs: refs, scope }) {
    const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === SOCIAL_PREP_ATTEMPT_RESULT_KIND) : null;
    const releaseId = releaseIdOf(scope);
    if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string' || releaseId === null) return { state: 'unauthorized' };
    const attempt = createSocialPrepCreationResultReader(db).findAttempt(ref.id, ref.key);
    if (!attempt) return { state: 'deleted' };
    const session = db.prepare('SELECT id, release_id, kind, state, expires_at FROM social_prep_sessions WHERE id = ?').get(attempt.sessionId);
    if (!session) return { state: 'deleted' };
    if (session.release_id !== releaseId) return { state: 'unauthorized' };
    const lapsed = session.state === 'issued' && formatSocialPrepTimestamp(now()) >= session.expires_at;
    return {
      state: 'available',
      result: {
        sessionId: session.id,
        releaseId: session.release_id,
        kind: session.kind,
        state: lapsed ? 'expired' : session.state,
        platforms: attempt.platforms,
      },
    };
  }

  const shared = {
    execution: 'database',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(SOCIAL_PREP_CREATION_REFUSALS),
    parseScope(raw) {
      const releaseId = releaseIdOf(raw);
      return releaseId === null ? null : socialPrepCreationScope(releaseId);
    },
    authorizeScope({ db, scope }) {
      const releaseId = releaseIdOf(scope);
      return releaseId !== null && db.prepare('SELECT 1 FROM releases WHERE id = ?').get(releaseId) !== undefined;
    },
    resolveResult: resolveAttempt,
    describeRefusal(code) {
      return SOCIAL_PREP_CREATION_REFUSALS[code] ? { message: SOCIAL_PREP_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const releaseId = releaseIdOf(scope);
      const title = releaseId === null ? null : db.prepare('SELECT title FROM releases WHERE id = ?').pluck().get(releaseId);
      return typeof title === 'string' && title.length > 0 ? `Social Preparation — ${title}` : 'Social Preparation';
    },
  };

  return [
    defineCreationAdapter({
      ...shared,
      operationType: SOCIAL_PREP_ACTIVATE_OPERATION,
      label: 'Prepare social posts',
      canonicalize: canonicalizeActivation,
      create: (call) => execute(call, (service, releaseId) => service.activate({
        releaseId,
        platforms: call.intent.platforms ?? undefined,
        reprepare: call.intent.reprepare,
        intentHash: call.intent.intentHash,
        expiresAt: call.intent.expiresAt,
      })),
    }),
    defineCreationAdapter({
      ...shared,
      operationType: SOCIAL_PREP_REISSUE_OPERATION,
      label: 'Reissue social preparation',
      canonicalize: canonicalizeReissue,
      create: (call) => execute(call, (service, releaseId) => service.reissue({
        releaseId,
        sessionId: call.intent.sessionId,
        intentHash: call.intent.intentHash,
        expiresAt: call.intent.expiresAt,
      })),
    }),
  ];
}
