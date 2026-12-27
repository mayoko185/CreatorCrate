/**
 * The application's own work on release notifications, as CreatorCrate Core
 * offers it: a thin client of its nine operations and nothing else
 * (native/creatorcrate-native/src/notifications.rs). Core selects the
 * releases, writes the payloads, decides what is due and stale, and keeps
 * every claim; there is no other implementation to fall back to.
 *
 * No web request is behind this work, so it is a class of its own with its own
 * request types: it carries no authority, takes none from a request it happens
 * to run beside, and none of what a request must be authorized for can be
 * asked for through it. This client is given to the notification runtime alone
 * and to no router; what an operator reads, saves and tests is asked for with
 * the request's own clients (catalogue-client.js, catalogue-changes.js).
 *
 * Destinations are named by an opaque digest and an attempt's end by its
 * normalized outcome. No address, token, provider answer or exception text is
 * ever part of a request.
 */
import { nativeJobChannel } from './job-delivery.js';
import { NOTIFICATION_READ } from './worker-protocol.js';

const KIND = 'notification_change';
// The kinds of record (`tag` of persistence/notifications.rs).
const CONFIGURATION = 173;
const PAYLOAD = 174;
// Core decides one in a few milliseconds.
const POLL_MS = 3;

/** Core refused the operation and did nothing, by its stable `code`. */
export class NotificationRefusal extends Error {
  constructor(operation, code) {
    super(`The notification operation "${operation}" was refused: ${code}.`);
    this.name = 'NotificationRefusal';
    this.code = code;
  }
}

/** An operation without an answer; what it did is unknown only if `uncertain`. */
export class NotificationOperationError extends Error {
  constructor(operation, { uncertain = false, cause } = {}) {
    super(`The notification operation "${operation}" ${uncertain ? 'could not be confirmed' : 'could not be done now'}.`, { cause });
    this.name = 'NotificationOperationError';
    this.uncertain = uncertain;
  }
}

/**
 * @param {object} opts
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createNotificationClient({ connection = null, channel: given = null, pollMs = POLL_MS } = {}) {
  if (!connection && !given) throw new TypeError('createNotificationClient requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // The one record of kind `kind` a read tells, without its kind, or null.
  async function read(name, query, kind) {
    try {
      return await channelOf().readPaged(NOTIFICATION_READ, { read: name, query }, () => {
        let told = null;
        return {
          record([of, ...values]) {
            if (of !== kind || told !== null) throw new TypeError(`the "${name}" read answered an unknown record`);
            told = values;
          },
          end: () => told,
        };
      });
    } catch (err) {
      throw new NotificationOperationError(name, { cause: err });
    }
  }

  // One operation, for the database `generation`: what it did.
  async function operate(operation, generation, members) {
    let told;
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    try {
      told = await channelOf().operate(delivery, KIND, JSON.stringify({ operation, generation, ...members }), pollMs);
    } catch (err) {
      throw new NotificationOperationError(operation, { uncertain: delivery.authorized, cause: err });
    }
    switch (told?.outcome) {
      case 'committed': return told.applied;
      case 'refused': throw new NotificationRefusal(operation, told.refusal);
      case 'failed': throw new NotificationOperationError(operation, { cause: new Error(told.failure ?? 'failed') });
      default:
        throw new NotificationOperationError(operation, { uncertain: delivery.authorized, cause: delivery.refusal ?? new Error(told?.failure ?? 'no outcome') });
    }
  }

  const making = ({ timeZone, destinations, baseUrl }) => ({ time_zone: timeZone, destinations, base_url: baseUrl });
  const claimed = ({ delivery, claim }) => ({ delivery, claim });

  return Object.freeze({
    /**
     * What a delivery cycle goes by: `{ generation, enabled, emailRecipient,
     * timeZone }`. Everything after it is asked for this database
     * `generation`, and refused (`stale_generation`) in another.
     */
    async configuration(timeZone) {
      const told = await read('configuration', { time_zone: timeZone }, CONFIGURATION);
      if (told === null) throw new NotificationOperationError('configuration');
      const [generation, enabled, emailRecipient, accepted] = told;
      return { generation, enabled: enabled === 1, emailRecipient, timeZone: accepted };
    },

    /**
     * Cancels what is unsent for a destination that changed, and gives back
     * what was claimed before the application started and never sent:
     * `{ cancelled, returned }`, the first by channel.
     */
    reconcile: (generation, destinations) => operate('reconcile', generation, { destinations }),

    /**
     * Makes the notices a later phase would supersede, one bounded page of
     * them: `{ created, scanned, more, undeliverable }`. A runtime is
     * `{ timeZone, destinations, baseUrl }`, here and below.
     */
    materializeUrgent: (generation, runtime) => operate('materialize_urgent', generation, making(runtime)),

    /** Makes the notices due of the next releases after `after`; `next` continues, 0 from the first. */
    materializePage: (generation, runtime, after) => operate('materialize_page', generation, { ...making(runtime), after }),

    /**
     * Claims what is due for one channel, at most five: `{ claims, cleared,
     * more, undeliverable }`, each claim `{ delivery, claim, attempt, inline }`.
     */
    claim: (generation, { timeZone, destinations }, channel) => operate('claim', generation, {
      time_zone: timeZone, channel, destinations: { [channel]: destinations[channel] },
    }),

    /** The payload of a claim that does not come with its check, or null once the claim is another's. */
    async payload(generation, { delivery, claim }) {
      const told = await read('payload', { generation, delivery, claim }, PAYLOAD);
      return told === null ? null : JSON.parse(told[0]);
    },

    /**
     * The last check of a claim, right before it is sent: `{ valid, payload }`
     * (the payload, if it comes with this) or `{ valid, code, cancelled }`.
     */
    async check(generation, claim, { timeZone, destinations }) {
      const told = await operate('check', generation, { ...claimed(claim), time_zone: timeZone, destinations });
      return told.valid && told.payload !== null ? { ...told, payload: JSON.parse(told.payload) } : told;
    },

    /** Gives back a claim nothing was sent for; whether it was still this one. */
    relinquish: async (generation, claim) => (await operate('relinquish', generation, claimed(claim))).applied,

    /**
     * How sending a claim ended (`{ outcome, failureCode, retryAfterMs }`):
     * `{ applied, state, next_attempt_at }`, not applied once the claim is
     * another's.
     */
    complete: (generation, claim, { outcome, failureCode = null, retryAfterMs = null }) => operate('complete', generation, {
      ...claimed(claim), outcome, failure_code: failureCode, retry_after_ms: retryAfterMs,
    }),

    /** Tells the Settings page how a channel's last attempt ended. */
    async recordResult(generation, channel, { outcome, failureCode = null }, nextAttemptAt = null) {
      await operate('record_result', generation, { channel, outcome, failure_code: failureCode, next_attempt_at: nextAttemptAt });
    },
  });
}
