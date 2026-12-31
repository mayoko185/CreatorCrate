/**
 * An operation of CreatorCrate Core, whether it changes files or the database
 * alone, that tells what it came to by a retained outcome: one job of its own
 * kind, submitted and authorized under the calling web request's own authority
 * and CSRF evidence, delivered once and followed to its end.
 *
 * What was never authorized did nothing, and a lost or missing outcome is
 * reported as unknown, never as failed. Nothing here asks for anything again.
 */
import { CatalogueChangeError } from './catalogue-changes.js';
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority } from './request-authority.js';

const POLL_MS = 3;

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 * @param {string} deps.kind - the job kind
 * @param {string} [deps.result] - the key of its result, where that is not its kind
 * @param {string|((project: number, specification: object) => string)} deps.grant - the
 *   label the kind is submitted under, or that of the project a specification
 *   names, or of the specification itself
 * @param {number} [deps.paths] - the most paths one operation declares to change,
 *   for a kind that requires them declared
 * @returns {(specification: object, matches: (told: object) => boolean, options?: { observe?: (reply: object) => void, creation?: object }) => Promise<object>}
 *   asks for one operation and resolves with its retained outcome. One that
 *   `matches` refuses is another's, and so tells nothing of this one.
 *   `observe` is handed each status of the job while it runs; `creation` is
 *   the keyed creation the request's authority is bound to (request-authority.js).
 */
export function createRetainedOperation({
  connection = null, channel: given = null, kind, result = kind, grant, paths = 0, pollMs = POLL_MS,
} = {}) {
  if (!connection && !given) throw new TypeError('An operation of CreatorCrate Core requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  return async function ask(specification, matches, { observe, creation } = {}) {
    const channel = channelOf();
    const notPerformed = (cause) => (refusesAuthority(cause)
      ? cause : new CatalogueChangeError('not_performed', { cause, busy: cause?.code === 'native_busy' }));
    let held;
    try {
      held = channel.reserve(null);
    } catch (err) {
      throw notPerformed(err);
    }
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    try {
      let told;
      try {
        const jobId = await channel.admit(null, { kind, project: typeof grant === 'function' ? grant(specification.project, specification) : grant });
        told = await channel.follow(delivery, {
          projectId: null,
          jobId,
          projectOperationCoordinator: null,
          prepare: async () => ({ text: JSON.stringify(specification), paths, ...(creation ? { creation } : {}) }),
          registration: null,
          pollMs,
          observe,
          consume: (reply) => reply.result?.[result] ?? null,
        });
      } catch (err) {
        throw delivery.authorized ? new CatalogueChangeError('uncertain', { cause: err }) : notPerformed(err);
      }
      if (!delivery.authorized) throw notPerformed(delivery.refusal);
      if (!told || !matches(told)) throw new CatalogueChangeError('uncertain');
      return told;
    } finally {
      held.release();
    }
  };
}
