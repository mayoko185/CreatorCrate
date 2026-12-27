import crypto from 'node:crypto';
import { effectiveTimeZone } from '../util/date.js';
import { RELEASE_NOTIFICATION_CHANNELS } from './release-notification-channels.js';
import { createReleaseNotificationLane, ReleaseNotificationLanePausedError } from './release-notification-lane.js';
import { computeDestinationIdentity } from './release-notification-transports/destination.js';
import { createSmtpSender, normalizeSmtpConfig, SMTP_DEFAULT_PORTS } from './release-notification-transports/smtp.js';
import { createNtfySender } from './release-notification-transports/ntfy.js';
import { createGotifySender } from './release-notification-transports/gotify.js';
import { createWebhookSender } from './release-notification-transports/webhook.js';
import { createTestNotificationPayload } from './release-notification-transports/shared.js';

/**
 * Pages of notices that will not wait one cycle may make while each reports
 * that more remain. It bounds one cycle's work; a backlog beyond it is reported
 * so the scheduler runs a short-delay continuation instead of waiting a full
 * minute.
 */
export const TIME_CRITICAL_PAGES_PER_CYCLE = 5;

const DEFAULT_SENDER_FACTORIES = Object.freeze({
  email: createSmtpSender,
  ntfy: createNtfySender,
  gotify: createGotifySender,
  webhook: createWebhookSender,
});

const UNEXPECTED_SEND_RESULT = Object.freeze({ outcome: 'transient_failure', failureCode: 'unexpected_error' });
/** Returned to Settings when a test cannot be admitted (shutdown or restore underway). */
const PAUSED_TEST_RESULT = Object.freeze({ ...UNEXPECTED_SEND_RESULT, sent: false });

function safeOrigin(value) {
  if (typeof value !== 'string') return null;
  try {
    const url = new URL(value);
    return url.protocol === 'http:' || url.protocol === 'https:' ? url.origin : null;
  } catch {
    return null;
  }
}

/** Keep only the normalized outcome fields; provider detail never leaves the runtime. */
function normalizeOutcome(result) {
  const outcome = result?.outcome;
  if (outcome === 'accepted') return { outcome };
  if (outcome === 'transient_failure' || outcome === 'permanent_failure') {
    const normalized = { outcome, failureCode: typeof result.failureCode === 'string' ? result.failureCode : 'unexpected_error' };
    if (outcome === 'transient_failure' && Number.isSafeInteger(result.retryAfterMs) && result.retryAfterMs > 0) {
      normalized.retryAfterMs = result.retryAfterMs;
    }
    return normalized;
  }
  return { ...UNEXPECTED_SEND_RESULT };
}

/**
 * Process-wide release-notification runtime: turns deployment transport
 * configuration into senders, sanitized Settings status, and destination
 * identities; owns the four fixed per-channel lanes; runs scheduled delivery
 * cycles and Send Test through those lanes; and takes part in shutdown and
 * live-restore pauses.
 *
 * It decides nothing about notifications. What is due, claimed, stale or to be
 * tried again is CreatorCrate Core's, asked through `client`
 * (src/native/notification-client.js); this process only sends. Nothing is held
 * in Core while it does.
 *
 * Every cycle and claim belongs to the database generation Core told it, and
 * Core refuses it in another. A pause closes admission and waits for everything
 * already begun, sends and requests to Core alike, so a Restore never replaces
 * the database under any of it.
 *
 * @param {object} deps
 * @param {object} [deps.transportConfig]
 * @param {object|null} [deps.client] - without one, only the channels' status
 *   and tests are served
 */
export function createReleaseNotificationRuntime({
  transportConfig = {},
  client = null,
  applicationLogger = null,
  now = () => new Date(),
  generateId = crypto.randomUUID,
  senderFactories = DEFAULT_SENDER_FACTORIES,
  timeCriticalPagesPerCycle = TIME_CRITICAL_PAGES_PER_CYCLE,
} = {}) {
  if (!Number.isSafeInteger(timeCriticalPagesPerCycle) || timeCriticalPagesPerCycle < 1) {
    throw new Error('Release notification time-critical page budget must be a positive safe integer.');
  }
  const config = {
    smtp: transportConfig?.smtp ?? {},
    ntfy: transportConfig?.ntfy ?? {},
    gotify: transportConfig?.gotify ?? {},
    webhook: transportConfig?.webhook ?? {},
  };
  const baseUrl = transportConfig?.baseUrl ?? null;
  const lanes = Object.fromEntries(RELEASE_NOTIFICATION_CHANNELS.map((channel) => [
    channel, createReleaseNotificationLane(),
  ]));
  // Endpoint/token senders depend on deployment configuration only.
  const fixedSenders = {
    ntfy: senderFactories.ntfy({ server: config.ntfy.server, topic: config.ntfy.topic, token: config.ntfy.token }),
    gotify: senderFactories.gotify({ server: config.gotify.server, token: config.gotify.token }),
    webhook: senderFactories.webhook({ url: config.webhook.url, token: config.webhook.token }),
  };
  // The SMTP recipient is a stored preference, so the email sender is derived
  // from the current recipient and rebuilt only when that recipient changes.
  let emailSender = null;
  let emailSenderRecipient;
  let pauseCount = 0;
  let stopped = false;
  // Continuation of the bounded sweep: the last release looked at, or 0 to
  // start (again) from the first, in the database `generation`. It is only a
  // position, so losing it merely restarts a sweep. It advances only after its
  // page was fully processed. Short-lived phases never wait for it.
  let sweep = { generation: null, after: 0 };
  let undeliverable = 0;
  // Everything begun that is not a lane's: cycles and tests.
  const activities = new Set();
  // Whether what is unsent for a destination that has changed was cancelled
  // since the start, or since the last pause, which may have ended with another
  // database.
  let reconciled = false;

  function track(activity) {
    const running = activity();
    activities.add(running);
    const ended = () => { activities.delete(running); };
    running.then(ended, ended);
    return running;
  }

  const isIdle = () => activities.size === 0 && Object.values(lanes).every((lane) => lane.isIdle());

  // An activity may give a lane work, and a lane's task may be what a cycle
  // waits for, so both are awaited until neither has any.
  async function waitForIdle() {
    while (!isIdle()) {
      // eslint-disable-next-line no-await-in-loop
      await Promise.all([
        ...Object.values(lanes).map((lane) => lane.waitForIdle()),
        ...[...activities].map((activity) => activity.catch(() => {})),
      ]);
    }
  }

  function smtpConfigFor(recipient) {
    return { ...config.smtp, to: recipient ?? null };
  }

  function senderFor(channel, emailRecipient) {
    if (channel !== 'email') return fixedSenders[channel];
    const recipient = emailRecipient ?? null;
    if (!emailSender || emailSenderRecipient !== recipient) {
      emailSender = senderFactories.email(smtpConfigFor(recipient));
      emailSenderRecipient = recipient;
    }
    return emailSender;
  }

  function readiness(channel, emailRecipient) {
    try {
      return senderFor(channel, emailRecipient).getReadiness();
    } catch {
      return { ready: false, reason: 'not_configured', authConfigured: false };
    }
  }

  function destinationInput(channel, emailRecipient) {
    switch (channel) {
      case 'email': {
        // The transport's own normalization supplies the effective port
        // (465/587 defaults), exactly what the sender will connect to.
        const normalized = normalizeSmtpConfig(smtpConfigFor(emailRecipient));
        return normalized.reason ? null : {
          host: normalized.host, port: normalized.port, from: normalized.from, to: normalized.to,
        };
      }
      case 'ntfy': return { server: config.ntfy.server, topic: config.ntfy.topic };
      case 'gotify': return { server: config.gotify.server, token: config.gotify.token };
      case 'webhook': return { url: config.webhook.url };
      default: return null;
    }
  }

  /**
   * channel -> opaque identity for every channel whose configuration is ready
   * now. Unready channels are absent, which Core treats as a temporary pause of
   * an established destination rather than a change.
   */
  function resolveDestinations(emailRecipient) {
    const destinations = {};
    for (const channel of RELEASE_NOTIFICATION_CHANNELS) {
      if (!readiness(channel, emailRecipient).ready) continue;
      const input = destinationInput(channel, emailRecipient);
      if (!input) continue;
      try {
        destinations[channel] = computeDestinationIdentity(channel, input);
      } catch {
        // Readiness and identity disagree only on malformed input; treat as unready.
      }
    }
    return destinations;
  }

  function summaryFor(channel) {
    switch (channel) {
      case 'email': {
        const { smtp } = config;
        const port = smtp.port ?? SMTP_DEFAULT_PORTS[smtp.security] ?? null;
        return {
          host: smtp.host ?? null,
          port: Number.isSafeInteger(port) ? port : null,
          security: smtp.security ?? null,
          sender: smtp.from ?? null,
          credentialsConfigured: Boolean(smtp.username && smtp.password),
        };
      }
      case 'ntfy':
        return {
          origin: safeOrigin(config.ntfy.server),
          topicConfigured: Boolean(config.ntfy.topic),
          tokenConfigured: Boolean(config.ntfy.token),
        };
      case 'gotify':
        return { origin: safeOrigin(config.gotify.server), tokenConfigured: Boolean(config.gotify.token) };
      case 'webhook':
        return {
          origin: safeOrigin(config.webhook.url),
          endpointConfigured: Boolean(config.webhook.url),
          tokenConfigured: Boolean(config.webhook.token),
        };
      default:
        return {};
    }
  }

  function isAdmitting() {
    return !stopped && pauseCount === 0;
  }

  function log(level, event, message, context = {}) {
    try {
      applicationLogger?.[level]?.({
        kind: 'diagnostic', subsystem: 'release_notifications', event, message, context,
      });
    } catch {
      // Diagnostics never alter delivery behavior.
    }
  }

  // Told once for each number of them, not every minute.
  function tellUndeliverable(count) {
    if (count === undeliverable) return;
    undeliverable = count;
    if (count === 0) return;
    log('warn', 'release_notifications.undeliverable', 'Release notifications are too large to be delivered and stay unsent.', { count });
  }

  /** What Core is asked with: the configuration now, and which destinations are ready under it. */
  async function readContext() {
    const configuration = await client.configuration(effectiveTimeZone());
    const { emailRecipient } = configuration;
    return { ...configuration, baseUrl, destinations: resolveDestinations(emailRecipient) };
  }

  // Never after a send was authorized: nothing was sent for this claim, so it
  // is given back instead of spending an attempt. Core leaves a newer claim of
  // the delivery untouched, and its lease bounds recovery if this fails.
  async function relinquish(generation, channel, claim) {
    try {
      await client.relinquish(generation, claim);
    } catch (error) {
      log('warn', 'release_notifications.relinquish.failed', 'Returning an unsent release notification claim failed.', {
        channel, errorName: error?.name ?? 'Error',
      });
    }
    return 'relinquished';
  }

  /**
   * One claimed delivery on its channel lane: Core's last check, then the send,
   * then its completion and the channel's recent result, all for the database
   * generation the claim was made in. There is no path to the sender that skips
   * a successful check. Resolves to 'relinquished' when the claim was given
   * back unsent.
   */
  async function deliverClaim(channel, claim, claimedIn) {
    const { generation } = claimedIn;
    let sender;
    let payload;
    try {
      if (!isAdmitting()) return await relinquish(generation, channel, claim);
      // Only the email destination depends on a stored preference, which may
      // have changed since the claim.
      const context = channel === 'email' ? await readContext() : claimedIn;
      sender = senderFor(channel, context.emailRecipient);
      if (!claim.inline) {
        payload = await client.payload(generation, claim);
        if (payload === null) return undefined;
      }
      const check = await client.check(generation, claim, context);
      if (!check.valid) {
        // Either the established destination is only temporarily unready, or
        // the lease expired before the send was authorized.
        const unsent = check.code === 'destination_unavailable' || check.code === 'claim_expired';
        return unsent ? await relinquish(generation, channel, claim) : undefined;
      }
      payload ??= check.payload;
    } catch (error) {
      await relinquish(generation, channel, claim);
      throw error;
    }

    let result;
    try {
      result = normalizeOutcome(await sender.send(payload, { deliveryId: claim.delivery }));
    } catch {
      result = { ...UNEXPECTED_SEND_RESULT };
    }
    const completion = await client.complete(generation, claim, result);
    // The retry instant shown in Settings is Core's persisted next attempt,
    // never the transport's raw Retry-After hint.
    try {
      await client.recordResult(generation, channel, result, completion.next_attempt_at);
    } catch (error) {
      log('warn', 'release_notifications.recent_result.failed', 'Recording a release notification result failed.', {
        channel, errorName: error?.name ?? 'Error',
      });
    }
    return undefined;
  }

  function enqueueClaim(channel, claim, context, wave) {
    const task = async () => {
      if (await deliverClaim(channel, claim, context) === 'relinquished') wave.relinquished += 1;
    };
    lanes[channel].run(task, { onDrop: () => relinquish(context.generation, channel, claim) }).catch((error) => {
      // Dropped unstarted work was already relinquished by its onDrop hook.
      if (error instanceof ReleaseNotificationLanePausedError) return;
      log('error', 'release_notifications.delivery.failed', 'A release notification delivery failed unexpectedly.', {
        channel, errorName: error?.name ?? 'Error',
      });
    });
  }

  /**
   * After a claim wave from a full candidate page, wait for that channel's
   * lane to drain (its queued claims run normally first), then request one
   * scheduler continuation so the next bounded wave is claimed promptly. No
   * request is made while admission is paused or stopped (the normal cadence
   * rediscovers the due rows afterwards), nor when every claim in the wave
   * was given back unsent and the page cleared no stale rows: that wave made
   * no progress, so reclaiming it at once could only spin.
   */
  function continueAfterFullWave(channel, wave, requestContinuation) {
    lanes[channel].waitForIdle().then(() => {
      if (!isAdmitting() || (wave.relinquished >= wave.size && wave.cleared === 0)) return;
      try {
        requestContinuation();
      } catch {
        // The normal cadence still claims the rest.
      }
    });
  }

  const PAUSED = Object.freeze({ skipped: true, reason: 'paused' });

  async function cycle({ continuation, requestContinuation }) {
    const context = await readContext();
    const { generation, destinations } = context;
    if (!reconciled) {
      if (!isAdmitting()) return PAUSED;
      // Before anything else is made or claimed, also while notifications are
      // off; one that failed is asked for again by the next cycle.
      await client.reconcile(generation, destinations);
      reconciled = true;
    }
    if (!context.enabled) return { skipped: true, reason: 'disabled' };
    let materialized = 0;
    let left = 0;
    let priorityBacklog = false;
    for (let page = 0; page < timeCriticalPagesPerCycle; page += 1) {
      if (!isAdmitting()) return PAUSED;
      // eslint-disable-next-line no-await-in-loop
      const pass = await client.materializeUrgent(generation, context);
      materialized += pass.created;
      left = Math.max(left, pass.undeliverable);
      priorityBacklog = pass.more;
      if (!priorityBacklog) break;
    }
    if (!continuation) {
      if (!isAdmitting()) return PAUSED;
      if (sweep.generation !== generation) sweep = { generation, after: 0 };
      const page = await client.materializePage(generation, context, sweep.after);
      sweep = { generation, after: page.next };
      materialized += page.created;
      left = Math.max(left, page.undeliverable);
    }
    let claimed = 0;
    for (const channel of Object.keys(destinations)) {
      if (!lanes[channel].isIdle()) continue;
      if (!isAdmitting()) return PAUSED;
      // eslint-disable-next-line no-await-in-loop
      const page = await client.claim(generation, context, channel);
      const wave = { size: page.claims.length, relinquished: 0, cleared: page.cleared };
      // A pause that came meanwhile has each of them given back.
      for (const claim of page.claims) enqueueClaim(channel, claim, context, wave);
      claimed += page.claims.length;
      left = Math.max(left, page.undeliverable);
      // A full candidate page only signals that more may remain, and only
      // one that claimed or cleared rows can expose different rows next.
      if (!page.more || (wave.size === 0 && wave.cleared === 0) || typeof requestContinuation !== 'function') continue;
      if (wave.size > 0) {
        continueAfterFullWave(channel, wave, requestContinuation);
      } else {
        // Only stale rows were cleared: no lane work to wait for, and the
        // scheduler defers this request until the cycle settles.
        requestContinuation();
      }
    }
    tellUndeliverable(left);
    return { skipped: false, materialized, claimed, priorityBacklog };
  }

  /**
   * What the Settings pages are given: nothing of it reads, claims or settles
   * a notification.
   */
  const settings = Object.freeze({
    getEffectiveTimeZone: effectiveTimeZone,

    /** Sanitized per-channel status; configuration only, no network I/O. */
    getChannelStatus({ emailRecipient = null } = {}) {
      return Object.fromEntries(RELEASE_NOTIFICATION_CHANNELS.map((channel) => [channel, {
        readiness: readiness(channel, emailRecipient),
        summary: summaryFor(channel),
      }]));
    },

    /**
     * Send a fresh, unpersisted test notification through the channel's normal
     * lane. No occurrence or delivery is made, and no claim or retry is
     * touched. Resolves with the sanitized outcome, once `record` was given it:
     * a pause waits for that too. A test refused by a pause is not recorded and
     * says so (`sent: false`).
     */
    async sendTest(channel, { emailRecipient = null, record = null } = {}) {
      if (!RELEASE_NOTIFICATION_CHANNELS.includes(channel)) {
        throw new TypeError('Unknown release notification channel.');
      }
      if (!isAdmitting()) return { ...PAUSED_TEST_RESULT };
      return track(async () => {
        const sender = senderFor(channel, emailRecipient);
        let result;
        if (!sender.getReadiness().ready) {
          result = { outcome: 'permanent_failure', failureCode: 'invalid_configuration' };
        } else {
          const deliveryId = generateId();
          const payload = createTestNotificationPayload({ eventId: generateId(), createdAt: now().toISOString() });
          try {
            const { outcome, failureCode } = normalizeOutcome(await lanes[channel].run(() => sender.send(payload, { deliveryId })));
            result = outcome === 'accepted' ? { outcome } : { outcome, failureCode };
          } catch (error) {
            if (error instanceof ReleaseNotificationLanePausedError) return { ...PAUSED_TEST_RESULT };
            result = { ...UNEXPECTED_SEND_RESULT };
          }
        }
        try {
          await record?.(result);
        } catch (error) {
          log('warn', 'release_notifications.recent_result.failed', 'Recording a release notification result failed.', {
            channel, errorName: error?.name ?? 'Error',
          });
        }
        return result;
      });
    },
  });

  return {
    lanes,
    settings,
    resolveDestinations,
    isAdmitting,

    /** Nothing begun is still under way: no cycle, send, test or request to Core. */
    isIdle,
    waitForIdle,

    /**
     * One scheduled cycle: destinations that changed, if this is the first
     * since a start or a pause; notices that will not wait, page by page up to
     * timeCriticalPagesPerCycle; then the next page of the sweep of every
     * release; then one page of claims for each channel whose lane is idle,
     * each claim queued on its channel's lane. Sends run after this resolves.
     * After a pause began it asks Core for nothing more.
     *
     * `priorityBacklog` reports that the page budget ran out with priority
     * work remaining. A `continuation` cycle (the scheduler's prompt
     * follow-up to such a backlog, or to a drained full claim wave) skips the
     * sweep, which is never time-critical, so it keeps its once-per-cycle pace.
     *
     * `requestContinuation` (supplied by the scheduler) is called once per
     * full candidate page that claimed or cleared rows: after that channel's
     * lane has drained its claims, or at once when the page only cleared
     * stale rows. An underfull page, or a full one that made no progress,
     * requests nothing.
     */
    async runCycle({ continuation = false, requestContinuation = null } = {}) {
      if (!isAdmitting()) return PAUSED;
      if (client === null) return { skipped: true, reason: 'unavailable' };
      return track(() => cycle({ continuation, requestContinuation }));
    },

    /**
     * Close admission for scheduled cycles, Send Test, and lane work; drop
     * unstarted lane tasks. The returned handle waits for everything begun,
     * the return of dropped claims and every request to Core included, and
     * reopens admission. The next cycle begins with the database Core then
     * serves, and starts nothing before that.
     */
    pauseForMaintenance() {
      pauseCount += 1;
      for (const lane of Object.values(lanes)) lane.pause();
      let released = false;
      return {
        waitForIdle,
        release: () => {
          if (released) return;
          released = true;
          pauseCount -= 1;
          if (!isAdmitting()) return;
          reconciled = false;
          for (const lane of Object.values(lanes)) lane.resume();
        },
      };
    },

    /** Permanent stop for shutdown; started sends are left to drain. */
    stop() {
      stopped = true;
      for (const lane of Object.values(lanes)) lane.pause();
    },
  };
}
