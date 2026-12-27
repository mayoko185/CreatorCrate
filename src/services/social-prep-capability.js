/**
 * The posting helper's bearer capability as its HTTP requests carry it, and
 * what a refusal of one is answered as.
 *
 * Nothing here decides whether a capability is good. CreatorCrate Core
 * compares it with the session it is presented for, in the transaction that
 * answers or changes that session (src/native/helper-client.js), in a fixed
 * order: the capability, its deadline, then the state of the attempt. A token
 * that is not written as one is refused before anything is asked.
 */
const BEARER_TOKEN = /^Bearer ([A-Za-z0-9_-]{43})$/;

export class SocialPrepCapabilityError extends Error {
  constructor(code, status, message) {
    super(message);
    this.name = 'SocialPrepCapabilityError';
    this.code = code;
    this.status = status;
  }
}

// What a token is used for: how its errors are named, and what an attempt is
// told that is in no state for it.
const USES = Object.freeze({
  media: { label: 'media', unfit: ['attempt_not_active', 'The preparation attempt is not active.'] },
  confirmation: { label: 'confirmation', unfit: ['attempt_not_confirmable', 'The preparation attempt cannot confirm posting.'] },
  release_link: { label: 'release link', unfit: ['attempt_not_link_editable', 'The preparation attempt cannot edit the release link.'] },
});

/** The token of an `Authorization` header, for `use`. */
export function bearerToken(authorization, use) {
  const { label } = USES[use];
  if (typeof authorization !== 'string' || authorization.length === 0) {
    throw new SocialPrepCapabilityError(`${use}_token_missing`, 401, `A ${label} token is required.`);
  }
  const match = BEARER_TOKEN.exec(authorization);
  if (!match) throw new SocialPrepCapabilityError(`${use}_token_malformed`, 401, `The ${label} token is malformed.`);
  return match[1];
}

/** The error a refusal of the capability itself is answered with, or null for any other. */
export function capabilityErrorOf(code, use) {
  const { label, unfit } = USES[use];
  switch (code) {
    case 'token_invalid': return new SocialPrepCapabilityError(`${use}_token_invalid`, 403, `The ${label} token is invalid.`);
    case 'token_expired': return new SocialPrepCapabilityError(`${use}_token_expired`, 401, `The ${label} token has expired.`);
    case 'attempt_superseded': return new SocialPrepCapabilityError(code, 409, 'The preparation attempt was superseded.');
    case 'attempt_finished': return new SocialPrepCapabilityError(code, 409, 'The preparation attempt has finished.');
    case 'attempt_not_active':
    case 'attempt_not_eligible': return new SocialPrepCapabilityError(unfit[0], 409, unfit[1]);
    default: return null;
  }
}
