/**
 * Whether the application database answers, as CreatorCrate Core reads it for
 * the unauthenticated health page (native/creatorcrate-native/src/health.rs).
 * The question takes nothing and is asked for no one: no operator, visitor or
 * capability is behind it, whatever request it is asked beside.
 */
import { nativeJobChannel } from './job-delivery.js';
import { HEALTH_READ } from './worker-protocol.js';

const POLL_MS = 3;

/**
 * @param {object} connection - the hosted worker connection
 * @returns {() => Promise<boolean>} false for whatever kept it from an
 *   answer: no room, no connection, a database being replaced or one that
 *   cannot be read
 */
export function createHealthProbe(connection) {
  return async () => {
    try {
      await nativeJobChannel(connection).read(HEALTH_READ, {}, { pollMs: POLL_MS });
      return true;
    } catch {
      return false;
    }
  };
}
