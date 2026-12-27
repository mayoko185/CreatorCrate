/**
 * Social Preparation as the posting helper uses it. Every rule of an attempt
 * (what may be prepared, reissued, redeemed, reported and confirmed, and when
 * it ends) is CreatorCrate Core's (native/creatorcrate-native/src/persistence/
 * social_prep.rs); this turns the helper's requests into what is asked of it
 * under their capability alone, and its answers into the helper's contract.
 */
import { HelperInputTooLargeError, HelperRefusal } from '../native/helper-client.js';
import { bearerToken, capabilityErrorOf } from './social-prep-capability.js';
import { digestToken, generateMediaToken } from './social-prep-tokens.js';

/** How long an issued launch can be redeemed, as long as an attempt may be silent. */
export const LAUNCH_MINUTES = 15;

export class SocialPrepServiceError extends Error {
  constructor(code, { issues = undefined, status = undefined } = {}) {
    super(`Social Preparation ${code.replaceAll('_', ' ')}`);
    this.name = 'SocialPrepServiceError';
    this.code = code;
    this.status = status ?? (['attempt_in_progress', 'attempt_not_reissuable'].includes(code) ? 409 : 422);
    if (issues) this.issues = issues;
  }
}

const invalidInput = (issue) => new SocialPrepServiceError('validation_failed', {
  issues: [{ code: issue, severity: 'blocking' }],
});

// What Core refused, as the service has always told it.
const REFUSALS = new Map([
  ['confirmation_target_not_owned', { status: 409 }],
  ['confirmation_conflict', { status: 409 }],
  ['platform_not_ready', { status: 409 }],
  ['release_link_not_eligible', { status: 409 }],
  ['platform_not_in_release', { status: 404 }],
  ['invalid_status_transition', {}],
]);

function serviceErrorOf({ code, fields }) {
  if (REFUSALS.has(code)) return new SocialPrepServiceError(code, REFUSALS.get(code));
  switch (code) {
    case 'RELEASE_LINK_CONFLICT': {
      const conflict = new SocialPrepServiceError('release_link_conflict', { status: 409 });
      conflict.currentReleaseLink = fields.releaseLink ?? null;
      return conflict;
    }
    case 'RELEASE_ARCHIVED':
    case 'RELEASE_PARENT_ARCHIVED': return new SocialPrepServiceError('release_not_editable', { status: 409 });
    case 'RELEASE_NOT_FOUND': return new SocialPrepServiceError('release_not_found', { status: 404 });
    case 'RELEASE_INVALID': return invalidInput('invalid_release_link');
    default: return null;
  }
}

/** @param {{ helper: object }} deps - src/native/helper-client.js */
export function createSocialPrepService({ helper }) {
  if (!helper) throw new TypeError('createSocialPrepService requires the helper client.');

  // Asks Core under the bearer token of `authorization`, used for `use`.
  async function under(authorization, use, ask) {
    const token = bearerToken(authorization, use);
    try {
      return await ask(token);
    } catch (err) {
      if (err instanceof HelperInputTooLargeError) throw invalidInput('invalid_input');
      if (!(err instanceof HelperRefusal)) throw err;
      throw capabilityErrorOf(err.code, use) ?? serviceErrorOf(err) ?? err;
    }
  }

  const confirmed = (platform, { status, postedAt, posted, total }) => ({
    target: { platform, status, posted_at: postedAt },
    completion: { postedCount: posted, totalCount: total, isComplete: total > 0 && posted === total },
  });

  return Object.freeze({
    /**
     * Redeems a launch intent for a bearer token of its own: `{ mediaToken,
     * prepared }`, what was prepared as `prepared` of the helper client tells
     * it, or null for an intent that redeems nothing (any more). Which of a
     * redemption and a reissue of the same attempt comes first is decided by
     * Core's one writer.
     */
    async redeem(intent) {
      const mediaToken = generateMediaToken();
      let session;
      try {
        session = await helper.redeem(intent, digestToken(mediaToken));
      } catch (err) {
        if (err instanceof HelperRefusal) return null;
        throw err;
      }
      return { mediaToken, prepared: await helper.prepared(mediaToken, session.session_id) };
    },

    /** The attempt and its platforms, while it runs. */
    status: ({ authorization, sessionId }) => under(authorization, 'media', (token) => helper.status(token, sessionId)),

    /** The current file of an asset the attempt was given. */
    findAsset: ({ authorization, sessionId, assetId }) => (
      under(authorization, 'media', (token) => helper.asset(token, sessionId, assetId))
    ),

    /** Records how the preparation of a platform goes; the last one to end finishes the attempt. */
    recordPlatformStatus: ({ authorization, sessionId, platform, status, detailCode = null, message = null }) => (
      under(authorization, 'media', async (token) => {
        const told = await helper.report(token, sessionId, platform, { status, detailCode, message });
        return {
          platform, status, detailCode, attempts: told.attempts, preparedAt: told.prepared_at,
          releaseId: told.release_id, projectId: told.project_id,
        };
      })
    ),

    readPostingConfirmation: ({ authorization, sessionId, platform }) => under(authorization, 'confirmation', async (token) => (
      confirmed(platform, await helper.posted(token, sessionId, platform))
    )),

    /** Marks a ready platform as posted; one that is already stays as it is. */
    confirmPlatformPosted: ({ authorization, sessionId, platform }) => under(authorization, 'confirmation', async (token) => {
      const { posted_at: postedAt, posted, total } = await helper.confirmPosted(token, sessionId, platform);
      return confirmed(platform, { status: 'posted', postedAt, posted, total });
    }),

    /** The link of the release the session is of, or null. */
    readReleaseLink: ({ authorization, sessionId }) => (
      under(authorization, 'release_link', (token) => helper.releaseLink(token, sessionId))
    ),

    /** Changes that link while it is `expectedReleaseLink`: `{ releaseLink, changed }`. */
    updateReleaseLink: ({ authorization, sessionId, releaseLink, expectedReleaseLink }) => (
      under(authorization, 'release_link', async (token) => {
        const { changed } = await helper.changeReleaseLink(token, sessionId, releaseLink, expectedReleaseLink);
        return { releaseLink: releaseLink?.trim() || null, changed };
      })
    ),
  });
}
