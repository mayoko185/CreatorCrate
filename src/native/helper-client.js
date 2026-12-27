/**
 * What a posting helper asks of its own Social Preparation session: a thin
 * client of CreatorCrate Core, which alone verifies the capability presented,
 * reads the session and changes it
 * (native/creatorcrate-native/src/helper.rs). There is no other
 * implementation to fall back to.
 *
 * Each request is authorized by the capability alone, as the session evidence
 * of its own native authorization (`Purpose::Capability`): the launch intent
 * to redeem a session, the bearer token for everything else. No cookie, no
 * operator session and no CSRF token is ever part of it, and what the operator
 * may do is refused under it. The session a request names is only a claim, and
 * the release is never named at all.
 *
 * Every refusal is Core's (`HelperRefusal`), decided in the transaction that
 * answers or writes. A change without an answer is `HelperChangeError`; what it
 * did is unknown only when it says so.
 */
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority, requestAuthorizer, runWithRequestAuthority } from './request-authority.js';
import { WorkerErrorResponse } from './worker-protocol.js';

const READ = 'helper_read';
// The kinds of record (`tag` of persistence/social_prep.rs).
const KIND = Object.freeze({
  REFUSED: 130, SESSION: 131, PREPARING: 133, COMPLETION: 134, LINK: 135, FILE: 136, PREPARED: 137, PREPARED_ASSET: 138,
});
// The operator's sign-out makes every authorization resolved before it stale,
// a helper's among them, although its capability is still good. Nothing was
// done under such a one, so it is resolved again.
const STALE_RETRIES = 3;
// What one request of the worker's protocol holds, with room for its other
// members. A change is one request, never paged.
const TEXT_BYTES = 60 * 1024;

/** Core refused what the helper asked, by its stable `code`; nothing was written. */
export class HelperRefusal extends Error {
  constructor(code, fields = {}) {
    super(`The helper's request was refused: ${code}.`);
    this.name = 'HelperRefusal';
    this.code = code;
    this.fields = fields;
  }
}

/** The change is larger than any the application stores. */
export class HelperInputTooLargeError extends Error {
  constructor() {
    super('The submission is too large.');
    this.name = 'HelperInputTooLargeError';
  }
}

/** A request without an answer: `status` is for the caller, unavailable when nothing was done. */
export class HelperRequestError extends Error {
  constructor(status, message, cause) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'HelperRequestError';
    this.status = status;
  }
}

const unavailable = (cause) => new HelperRequestError(503, 'Social Preparation is not available right now. Try again in a moment.', cause);
const uncertain = (cause) => new HelperRequestError(500, 'The change could not be confirmed.', cause);

/**
 * @param {object} opts
 * @param {object} opts.authority - the native authority (auth/native-authority.js)
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createHelperClient({ authority, connection = null, channel: given = null }) {
  if (!authority || (!connection && !given)) throw new TypeError('createHelperClient requires the native authority and the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // Runs `ask` under `capability` alone.
  async function under(capability, ask) {
    const authorize = requestAuthorizer(authority, () => ({ session: capability }));
    for (let attempt = 0; ; attempt += 1) {
      try {
        // eslint-disable-next-line no-await-in-loop
        return await runWithRequestAuthority(authorize, ask);
      } catch (err) {
        if (err instanceof WorkerErrorResponse && err.code === 'authority_stale' && attempt < STALE_RETRIES) continue;
        // What is no capability at all is none of any session.
        if (refusesAuthority(err)) throw new HelperRefusal(err.code === 'capability_invalid' ? 'token_invalid' : err.code);
        throw err;
      }
    }
  }

  // The records of one read about the session `sessionId`, by kind.
  async function read(token, sessionId, name, query = {}) {
    let told;
    try {
      told = await under(token, () => channelOf().readPaged(READ, { read: name, subject: `session:${sessionId}`, query }, () => {
        const records = new Map();
        return {
          record([kind, ...values]) {
            if (!records.has(kind)) records.set(kind, []);
            records.get(kind).push(values);
          },
          end: () => records,
        };
      }));
    } catch (err) {
      throw err instanceof HelperRefusal ? err : unavailable(err);
    }
    const [refused] = told.get(KIND.REFUSED) ?? [];
    if (refused) throw new HelperRefusal(refused[0]);
    return told;
  }

  // One change under `capability`: what it applied.
  async function change(capability, what, members) {
    if (Buffer.byteLength(JSON.stringify(members)) > TEXT_BYTES) {
      throw new HelperInputTooLargeError();
    }
    let told;
    try {
      told = await under(capability, () => channelOf().changeForHelper({ change: what, ...members }));
    } catch (err) {
      if (err instanceof HelperRefusal) throw err;
      throw err?.code === 'interrupted' ? uncertain(err) : unavailable(err);
    }
    switch (told?.outcome) {
      case 'committed': return told.applied;
      case 'refused': throw new HelperRefusal(told.refusal, told.fields);
      case 'failed': throw unavailable(new Error(told.failure ?? 'failed'));
      default: throw uncertain(new Error(told?.failure ?? 'the change ended without an outcome'));
    }
  }

  // Where the platforms the session has stand.
  const platformsOf = (told) => (told.get(KIND.PREPARING) ?? []).map((
    [platform, status, detailCode, attempts, preparedAt, postedAt],
  ) => ({ platform, status, detailCode, attempts, preparedAt, postedAt }));

  function sessionOf(told) {
    const [[id, releaseId, state, attemptDeadlineAt]] = told.get(KIND.SESSION);
    return { id, releaseId, state, attemptDeadlineAt, platforms: platformsOf(told) };
  }

  return Object.freeze({
    /**
     * Redeems the session of `intent` for the bearer token `tokenDigest` is of:
     * `{ session_id, release_id }`. Once only; Core orders it with a reissue
     * of the same session, and whichever commits first decides.
     */
    redeem: (intent, tokenDigest) => change(intent, 'redeem', { token_digest: tokenDigest }),

    /** `{ id, releaseId, state, attemptDeadlineAt, platforms }`. */
    status: async (token, sessionId) => sessionOf(await read(token, sessionId, 'status')),

    /**
     * What was prepared, for whoever has just redeemed it: the status, with
     * the release's `title` and `description`, its `projectDir`, the Windows
     * folder of the projects (or null) and the recorded `assets`.
     */
    async prepared(token, sessionId) {
      const told = await read(token, sessionId, 'prepared');
      const [[title, description, projectDir, windowsRoot]] = told.get(KIND.PREPARED);
      const assets = (told.get(KIND.PREPARED_ASSET) ?? []).map((
        [assetId, role, sortOrder, filename, extension, mimeType, sizeBytes, relativePath, isPresent],
      ) => ({
        asset_id: assetId,
        role,
        sort_order: sortOrder,
        filename,
        extension,
        mime_type: mimeType,
        size_bytes: sizeBytes,
        relative_path: relativePath,
        is_present: isPresent,
      }));
      return { ...sessionOf(told), title, description, projectDir, windowsRoot, assets };
    },

    /** The file of an asset the session was given, as it is recorded now. */
    async asset(token, sessionId, assetId) {
      const [[projectDir, relativePath, filename, mimeType]] = (await read(token, sessionId, 'asset', { asset: assetId })).get(KIND.FILE);
      return { projectDir, relativePath, filename, mimeType };
    },

    /** Where a platform stands and how many of the release's are posted: `{ status, postedAt, posted, total }`. */
    async posted(token, sessionId, platform) {
      const told = await read(token, sessionId, 'posted', { platform });
      const [{ status, postedAt }] = platformsOf(told);
      const [[posted, total]] = told.get(KIND.COMPLETION);
      return { status, postedAt, posted, total };
    },

    /** The release's link, or null. */
    releaseLink: async (token, sessionId) => (await read(token, sessionId, 'link')).get(KIND.LINK)[0][0],

    /** `{ release_id, project_id, attempts, prepared_at }`; the last platform to end finishes the session with it. */
    report: (token, sessionId, platform, { status, detailCode, message }) => change(token, 'report', {
      session: sessionId, platform, status, detail_code: detailCode?.toWellFormed(), message: message?.toWellFormed(),
    }),

    /** `{ posted_at, posted, total }`, also for a platform already confirmed. */
    confirmPosted: (token, sessionId, platform) => change(token, 'posted', { session: sessionId, platform }),

    /** `{ release_id, project_id, changed }`; only while the stored link is `expected`. */
    changeReleaseLink: (token, sessionId, link, expected) => change(token, 'link', {
      session: sessionId, link: link?.toWellFormed(), expected_link: expected?.toWellFormed(),
    }),
  });
}
