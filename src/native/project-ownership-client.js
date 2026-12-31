/**
 * The recovery of a project directory's ownership, as an operator asks for it
 * (PM-1C2), in the application's terms. CreatorCrate Core alone looks at the
 * directory and its marker, decides what can be done and does it
 * (native/creatorcrate-native/src/ownership/recovery.rs); nothing here reads a
 * file or the database, and there is no other implementation to fall back to.
 *
 * Looking is a read under the calling request's own authority; recovering is
 * one job, submitted and authorized under that request's authority and CSRF
 * evidence. A recovery carries the `statusVersion` of the status the operator
 * confirmed, and Core refuses it once anything of that changed. Neither is ever
 * asked for by anything but such a request, nor asked again by itself.
 */
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority } from './request-authority.js';

/** The job kind, and the key of its result (crate::ownership::recovery::KIND). */
export const OWNERSHIP_RECOVERY_JOB_KIND = 'project_ownership_recovery';
const POLL_MS = 3;

export const PROJECT_OWNERSHIP_RECOVERY_ERROR_CODES = Object.freeze([
  'RECOVERY_CONFIRMATION_REQUIRED', // 400: no/invalid statusVersion
  'PROJECT_NOT_FOUND', // 404
  'RECOVERY_STATE_CHANGED', // 409: statusVersion is stale, or state changed mid-attempt
  'RECOVERY_NOT_REQUIRED', // 409: nothing to recover
  'RECOVERY_BLOCKED', // 409: needs manual/filesystem resolution; `reason` says why
  'RECOVERY_UNAVAILABLE', // 503: retry later; `reason` says why
]);

const HTTP_STATUS = {
  RECOVERY_CONFIRMATION_REQUIRED: 400,
  PROJECT_NOT_FOUND: 404,
  RECOVERY_STATE_CHANGED: 409,
  RECOVERY_NOT_REQUIRED: 409,
  RECOVERY_BLOCKED: 409,
  RECOVERY_UNAVAILABLE: 503,
};

const MESSAGES = {
  RECOVERY_CONFIRMATION_REQUIRED: 'Ownership recovery must be confirmed against the current recovery status.',
  PROJECT_NOT_FOUND: 'Project not found.',
  RECOVERY_STATE_CHANGED: 'Project ownership state changed since it was reviewed. Review the current status and confirm again.',
  RECOVERY_NOT_REQUIRED: 'Project directory ownership does not need recovery.',
  RECOVERY_BLOCKED: 'Project directory ownership cannot be recovered automatically from this state.',
  RECOVERY_UNAVAILABLE: 'Project directory ownership cannot be recovered right now. Try again later.',
};

/**
 * Messages never contain paths or tokens. `status` is the HTTP status;
 * `recovery` (when present) is the fresh public status.
 */
export class ProjectOwnershipRecoveryError extends Error {
  constructor(code, { reason = null, recovery = null, cause } = {}) {
    super(MESSAGES[code], cause === undefined ? undefined : { cause });
    this.name = 'ProjectOwnershipRecoveryError';
    this.code = code;
    this.status = HTTP_STATUS[code];
    this.reason = reason;
    this.recovery = recovery;
  }
}

const STATUS_VERSION_RE = /^[0-9a-f]{32}$/;
const OUTCOMES = new Set(['recovered', 'already-bound', 'refused']);

/** A project's status as Core tells it, as the page takes it; null for an unknown project. */
export function recoveryStatusOf(told) {
  if (told === null) return null;
  const { project_id: projectId, action, reason, plan, binding, marker, classification, status_version: statusVersion } = told;
  return { projectId, action, reason, plan, binding, marker, classification, statusVersion };
}

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 * @param {ReturnType<import('./catalogue-client.js').createCatalogueReads>} deps.catalogueReads
 * @param {ReturnType<import('../services/project-operation-coordinator.js').createProjectOperationCoordinator>} deps.projectOperationCoordinator
 *   The application's one coordinator, which the operations this process still carries out itself hold.
 */
export function createProjectOwnershipClient({
  connection = null, channel: given = null, catalogueReads, projectOperationCoordinator, pollMs = POLL_MS,
} = {}) {
  if (!connection && !given) throw new TypeError('createProjectOwnershipClient requires the hosted worker connection.');
  if (!catalogueReads) throw new TypeError('createProjectOwnershipClient requires the catalogue reads of CreatorCrate Core.');
  if (!projectOperationCoordinator) throw new TypeError('createProjectOwnershipClient requires the projectOperationCoordinator.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));
  const fail = (code, extra) => new ProjectOwnershipRecoveryError(code, extra);

  // The request's own refusal is its page's to tell. Whatever else kept Core
  // from answering leaves a state the next look tells and a later attempt
  // completes, so it is told as one to try again.
  const unanswered = (err) => (refusesAuthority(err) ? err : fail('RECOVERY_UNAVAILABLE', { reason: 'recovery-failed', cause: err }));

  async function askCore(projectId, statusVersion) {
    const channel = channelOf();
    let reservation;
    try {
      reservation = channel.reserve(null);
    } catch (err) {
      throw unanswered(err);
    }
    try {
      const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
      const jobId = await channel.admit(null, {
        kind: OWNERSHIP_RECOVERY_JOB_KIND, project: String(projectId), status_version: statusVersion,
      });
      const told = await channel.follow(delivery, {
        projectId: null,
        jobId,
        projectOperationCoordinator: null,
        registration: null,
        pollMs,
        prepare: () => ({ text: '', paths: 0 }),
        consume: (reply) => reply.result?.[OWNERSHIP_RECOVERY_JOB_KIND] ?? null,
      });
      if (delivery.refusal !== undefined) throw delivery.refusal;
      if (told?.project !== projectId || !OUTCOMES.has(told.outcome)) throw new Error('Core reported no outcome of the ownership recovery.');
      return told;
    } catch (err) {
      throw unanswered(err);
    } finally {
      reservation.release();
    }
  }

  return Object.freeze({
    /**
     * The project's public recovery status (no path, no token): `{ projectId,
     * action, reason, plan, binding, marker, classification, statusVersion }`,
     * or null for an unknown project. Looking changes no file and no
     * ownership; it only has Core forget a stored attention note that sound
     * ownership contradicts.
     */
    getRecoveryStatus: async (projectId) => recoveryStatusOf(await catalogueReads.projects.ownershipRecovery(projectId)),

    /**
     * Recovers one project's ownership. `statusVersion` must be that of the
     * status the operator confirmed.
     *
     * An operation of this process that has the project may be moving or
     * reading its files, so a recovery beside one is refused at once
     * (`project-busy`), and one is not begun beside a recovery. Core's own work
     * takes no part in that. Transitional (MR-D13), as in asset-action-client.js.
     *
     * @returns {Promise<{ outcome: 'recovered'|'already-bound', plan?: string, cleanup: string, recovery: object }>}
     * @throws {ProjectOwnershipRecoveryError}
     */
    async recover(projectId, { statusVersion } = {}) {
      if (typeof statusVersion !== 'string' || !STATUS_VERSION_RE.test(statusVersion)) throw fail('RECOVERY_CONFIRMATION_REQUIRED');
      if (projectOperationCoordinator.isActive(projectId)) throw fail('RECOVERY_UNAVAILABLE', { reason: 'project-busy' });
      const told = await projectOperationCoordinator.runAsync(projectId, () => askCore(projectId, statusVersion));
      const recovery = recoveryStatusOf(told.recovery);
      if (told.outcome === 'refused') throw fail(told.code, { reason: told.reason, recovery });
      return { outcome: told.outcome, ...(told.plan === null ? {} : { plan: told.plan }), cleanup: told.cleanup, recovery };
    },
  });
}
