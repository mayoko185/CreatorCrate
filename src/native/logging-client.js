/**
 * What the application appends to its log, and the keeping of that log within
 * its fixed bounds, as CreatorCrate Core offers it: a thin client of its two
 * observation operations and nothing else
 * (native/creatorcrate-native/src/observations.rs). Core checks, redacts and
 * writes every record; there is no other implementation to fall back to.
 *
 * No web request is behind this work, whatever request it runs beside, so it
 * is a class of its own with its own request types, apart from the
 * application's notification work too: it carries no authority, takes none,
 * and nothing a request must be authorized for can be asked for through it.
 * This client is given to the application's logger alone
 * (services/application-logger.js) and to no router; what an operator reads,
 * exports and clears of the log is asked for with the request's own clients
 * (catalogue-client.js, catalogue-changes.js).
 *
 * Nothing here waits for room or asks again: an operation there is no room
 * for is refused at once, and its caller drops it.
 */
import { nativeJobChannel, overloaded } from './job-delivery.js';
import { OBSERVATION_APPEND, OBSERVATION_PRUNE, WorkerErrorResponse, WorkerProtocolError } from './worker-protocol.js';

const KIND = 'observation';

/**
 * An operation that did not do what it was asked, by a `reason` that tells
 * nothing of the record: `busy`, `unavailable`, `oversized`, `refused`,
 * `stale` (another database generation), `failed` (certainly nothing) or
 * `uncertain`.
 */
export class LoggingError extends Error {
  constructor(reason, { cause } = {}) {
    super(`The application log's operation was not completed (${reason}).`, cause === undefined ? undefined : { cause });
    this.name = 'LoggingError';
    this.reason = reason;
  }
}

function reasonOf(err) {
  if (overloaded(err)) return 'busy';
  if (err instanceof WorkerProtocolError && err.code === 'message_too_large') return 'oversized';
  if (err instanceof WorkerErrorResponse) return err.code === 'malformed_message' ? 'refused' : 'unavailable';
  return err?.code === 'interrupted' ? 'uncertain' : 'unavailable';
}

/**
 * @param {object} opts
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createLoggingClient({ connection = null, channel: given = null } = {}) {
  if (!connection && !given) throw new TypeError('createLoggingClient requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  async function operate(type, fields) {
    let told;
    try {
      told = await channelOf().recordObservation(type, fields, KIND);
    } catch (err) {
      throw new LoggingError(reasonOf(err), { cause: err });
    }
    switch (told?.outcome) {
      case 'committed': return told;
      case 'refused': throw new LoggingError(told.refusal === 'stale_generation' ? 'stale' : 'refused');
      case 'failed': throw new LoggingError('failed');
      default: throw new LoggingError('uncertain');
    }
  }

  return Object.freeze({
    /** Appends one record to the log of the database `generation`; resolves once it is committed. */
    async append(generation, {
      occurredAtMs, level, kind, subsystem, event, message, projectId, correlationId, context, error,
    }) {
      await operate(OBSERVATION_APPEND, {
        generation,
        occurred_at_ms: occurredAtMs,
        level,
        kind,
        subsystem,
        event,
        message,
        project_id: projectId,
        correlation_id: correlationId,
        context,
        ...(error === undefined ? {} : { error }),
      });
    },

    /** Removes what the fixed retention no longer keeps; resolves with how many records. */
    prune: async (generation) => (await operate(OBSERVATION_PRUNE, { generation })).removed,
  });
}
