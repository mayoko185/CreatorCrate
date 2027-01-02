/**
 * The scan of the global Watermarks as an operator asks for it. CreatorCrate
 * Core alone looks at their files, decides what is a Watermark and records it
 * (native/creatorcrate-native/src/watermark/scan.rs); nothing here reads a file
 * or the database, and there is no other implementation to fall back to. The
 * scans that nobody asks for, of a start and in the deployment's interval, are
 * Core's own and do not pass here.
 *
 * A scan is one job, submitted and authorized under the calling request's own
 * authority and CSRF evidence, and never asked again by itself: what one that
 * was cut off had recorded, the next one finds recorded.
 */
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority } from './request-authority.js';

/** The job kind, and the key of its result (crate::watermark::scan::KIND). */
export const WATERMARK_SCAN_JOB_KIND = 'watermark_scan';
/** The one grant its jobs are submitted under (crate::watermark::scan::GRANT). */
export const WATERMARK_SCAN_GRANT = 'watermark-scan';
const POLL_MS = 3;
const COUNTS = ['added', 'updated', 'restored', 'removed', 'total'];

/**
 * Nothing is known to have been recorded. `code` is Core's own where it said
 * why; `status`, where there is one, is the HTTP status.
 */
export class WatermarkScanError extends Error {
  constructor(message, { code = 'WATERMARK_SCAN_FAILED', cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'WatermarkScanError';
    this.code = code;
    if (code === 'WATERMARK_SCAN_INTERRUPTED' || code === 'WATERMARK_SCAN_BUSY') this.status = 503;
    else if (code === 'WATERMARK_SCAN_FAILED') this.status = 500;
  }
}

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 */
export function createWatermarkScanClient({ connection = null, channel: given = null, pollMs = POLL_MS } = {}) {
  if (!connection && !given) throw new TypeError('createWatermarkScanClient requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // The request's own refusal is its page's to tell.
  const unanswered = (err) => (err instanceof WatermarkScanError || refusesAuthority(err)
    ? err
    : new WatermarkScanError('The Watermark scan could not be completed.', { cause: err }));

  return Object.freeze({
    /**
     * Scans everything and records it: `{ added, updated, restored, removed,
     * total, failed, errors? }`. `failed` counts every file that could not be
     * used; `errors` (`{ relativePath, code }`) names them as far as one reply
     * holds.
     *
     * @throws {WatermarkScanError}
     */
    async scan() {
      const channel = channelOf();
      let reservation;
      try {
        reservation = channel.reserve(null);
      } catch (err) {
        throw unanswered(err);
      }
      try {
        const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
        const jobId = await channel.admit(null, { kind: WATERMARK_SCAN_JOB_KIND, project: WATERMARK_SCAN_GRANT });
        const told = await channel.follow(delivery, {
          projectId: null,
          jobId,
          registration: null,
          pollMs,
          prepare: () => ({ text: '', paths: 0 }),
          consume: (reply) => reply.result?.[WATERMARK_SCAN_JOB_KIND] ?? null,
        });
        if (delivery.refusal !== undefined) throw delivery.refusal;
        if (told?.scan === null && typeof told.code === 'string') throw new WatermarkScanError(told.message, { code: told.code });
        const { failed, errors } = told?.scan ?? {};
        const counts = COUNTS.map((name) => [name, told?.scan?.[name]]);
        if (![...counts, ['failed', failed]].every(([, count]) => Number.isSafeInteger(count)) || !Array.isArray(errors)) {
          throw new Error('Core reported no outcome of the Watermark scan.');
        }
        return { ...Object.fromEntries(counts), failed, ...(errors.length > 0 ? { errors: errors.map(({ relativePath, code }) => ({ relativePath, code })) } : {}) };
      } catch (err) {
        throw unanswered(err);
      } finally {
        reservation.release();
      }
    },
  });
}
