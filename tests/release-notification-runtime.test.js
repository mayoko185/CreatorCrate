import { describe, it, expect, beforeEach, vi } from 'vitest';
import { createConfig } from '../src/config.js';
import { NotificationRefusal } from '../src/native/notification-client.js';
import { runWithRequestAuthority } from '../src/native/request-authority.js';
import { computeDestinationIdentity } from '../src/services/release-notification-transports/destination.js';
import { createReleaseNotificationRuntime, TIME_CRITICAL_PAGES_PER_CYCLE } from '../src/services/release-notification-runtime.js';
import {
  createReleaseNotificationScheduler,
  RELEASE_NOTIFICATION_CONTINUATION_DELAY_MS,
} from '../src/services/release-notification-scheduler.js';
import { createReleaseNotificationLane, ReleaseNotificationLanePausedError } from '../src/services/release-notification-lane.js';
import { createSmtpSender } from '../src/services/release-notification-transports/smtp.js';
import { createNtfySender } from '../src/services/release-notification-transports/ntfy.js';
import { createGotifySender } from '../src/services/release-notification-transports/gotify.js';
import { createWebhookSender } from '../src/services/release-notification-transports/webhook.js';
import { effectiveTimeZone } from '../src/util/date.js';
import { createNotificationClientDouble } from './helpers/notification-client-double.js';

const CHANNELS = ['email', 'ntfy', 'gotify', 'webhook'];

const SECRETS = {
  smtpPassword: 'smtp-pass-7f3a91',
  smtpUsername: 'smtp-user-4410',
  ntfyToken: 'tk_ntfytoken0192',
  ntfyTopic: 'privatetopic8812',
  gotifyToken: 'AgotifyApp.9921',
  webhookPath: '/hooks/in/secretpath-5521',
  webhookQuery: 'sig=querysecret-6630',
  webhookToken: 'bearer-webhook-3381',
};

const FULL_ENV = {
  RELEASE_NOTIFICATIONS_BASE_URL: 'https://cc.example.test/app',
  RELEASE_NOTIFICATIONS_SMTP_HOST: 'smtp.example.test',
  RELEASE_NOTIFICATIONS_SMTP_SECURITY: 'starttls',
  RELEASE_NOTIFICATIONS_SMTP_USERNAME: SECRETS.smtpUsername,
  RELEASE_NOTIFICATIONS_SMTP_PASSWORD: SECRETS.smtpPassword,
  RELEASE_NOTIFICATIONS_SMTP_FROM: 'cc@example.test',
  RELEASE_NOTIFICATIONS_NTFY_URL: 'https://ntfy.example.test',
  RELEASE_NOTIFICATIONS_NTFY_TOPIC: SECRETS.ntfyTopic,
  RELEASE_NOTIFICATIONS_NTFY_TOKEN: SECRETS.ntfyToken,
  RELEASE_NOTIFICATIONS_GOTIFY_URL: 'https://gotify.example.test',
  RELEASE_NOTIFICATIONS_GOTIFY_TOKEN: SECRETS.gotifyToken,
  RELEASE_NOTIFICATIONS_WEBHOOK_URL: `https://hooks.example.test${SECRETS.webhookPath}?${SECRETS.webhookQuery}`,
  RELEASE_NOTIFICATIONS_WEBHOOK_TOKEN: SECRETS.webhookToken,
};

const REAL_FACTORIES = {
  email: createSmtpSender, ntfy: createNtfySender, gotify: createGotifySender, webhook: createWebhookSender,
};

function deferred() {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
}

async function flush(times = 40) {
  for (let i = 0; i < times; i += 1) await new Promise((resolve) => setImmediate(resolve));
}

const transportConfig = (env = FULL_ENV) => createConfig(env).releaseNotifications;

/**
 * Real readiness with a controllable send: every send is recorded and returns
 * a promise the test settles, so no real network or sleeps are used.
 */
function createFakeTransports({ autoResult = null } = {}) {
  const sends = [];
  // Channels whose readiness the test has temporarily withdrawn.
  const unready = new Set();
  const configs = { email: [], ntfy: [], gotify: [], webhook: [] };
  const factories = Object.fromEntries(CHANNELS.map((channel) => [channel, (config) => {
    configs[channel].push(config);
    const real = REAL_FACTORIES[channel](config);
    return {
      channel,
      getReadiness: () => (unready.has(channel) ? { ready: false, reason: 'missing_server', authConfigured: false } : real.getReadiness()),
      send(payload, context) {
        const pending = deferred();
        sends.push({ channel, payload, context, resolve: pending.resolve });
        // A function autoResult returning undefined leaves that send for the test to settle.
        const result = typeof autoResult === 'function' ? autoResult(channel, payload) : autoResult;
        if (result) pending.resolve(result);
        return pending.promise;
      },
    };
  }]));
  return { factories, configs, sends, unready, sendsFor: (channel) => sends.filter((send) => send.channel === channel) };
}

describe('release notification configuration', () => {
  it('parses an environment with no notification variables without failing', () => {
    expect(createConfig({}).releaseNotifications).toEqual({
      baseUrl: null,
      baseUrlInvalid: false,
      smtp: { host: null, port: null, security: 'starttls', username: null, password: null, from: null },
      ntfy: { server: null, topic: null, token: null },
      gotify: { server: null, token: null },
      webhook: { url: null, token: null },
    });
  });

  it('parses SMTP values, keeping a malformed port as a not-ready value instead of failing startup', () => {
    expect(createConfig({ RELEASE_NOTIFICATIONS_SMTP_PORT: '2525' }).releaseNotifications.smtp.port).toBe(2525);
    expect(createConfig({ RELEASE_NOTIFICATIONS_SMTP_PORT: 'abc' }).releaseNotifications.smtp.port).toBeNaN();
    expect(createConfig({ RELEASE_NOTIFICATIONS_SMTP_SECURITY: ' TLS ' }).releaseNotifications.smtp.security).toBe('tls');
    // Passwords are not trimmed.
    expect(createConfig({ RELEASE_NOTIFICATIONS_SMTP_PASSWORD: ' p w ' }).releaseNotifications.smtp.password).toBe(' p w ');
  });

  it('accepts an http(s) base URL (path prefixes kept) and rejects unsafe forms without echoing them', () => {
    expect(createConfig({ RELEASE_NOTIFICATIONS_BASE_URL: 'https://cc.example.test/app/' }).releaseNotifications)
      .toMatchObject({ baseUrl: 'https://cc.example.test/app', baseUrlInvalid: false });
    for (const value of [
      'ftp://cc.example.test', 'https://user:pw@cc.example.test', 'https://cc.example.test/?token=x',
      'https://cc.example.test/#x', 'not a url',
    ]) {
      expect(createConfig({ RELEASE_NOTIFICATIONS_BASE_URL: value }).releaseNotifications)
        .toMatchObject({ baseUrl: null, baseUrlInvalid: true });
    }
  });
});

describe('release notification lane', () => {
  it('serializes work within a lane', async () => {
    const lane = createReleaseNotificationLane();
    const first = deferred();
    const order = [];
    const a = lane.run(async () => { order.push('a'); await first.promise; order.push('a done'); });
    const b = lane.run(async () => { order.push('b'); });
    await flush();
    expect(order).toEqual(['a']);
    expect(lane.isIdle()).toBe(false);
    first.resolve();
    await Promise.all([a, b]);
    expect(order).toEqual(['a', 'a done', 'b']);
  });

  it('drops only unstarted work on a pause, once, and lets the running task finish', async () => {
    const lane = createReleaseNotificationLane();
    const running = deferred();
    const dropped = vi.fn();
    const started = lane.run(() => running.promise, { onDrop: dropped });
    await flush();
    const queued = lane.run(async () => 'never', { onDrop: dropped });
    queued.catch(() => {});
    lane.pause();
    await expect(queued).rejects.toBeInstanceOf(ReleaseNotificationLanePausedError);
    await expect(lane.run(async () => 'never', { onDrop: dropped })).rejects.toBeInstanceOf(ReleaseNotificationLanePausedError);
    expect(dropped).toHaveBeenCalledTimes(2);
    let idle = false;
    lane.waitForIdle().then(() => { idle = true; });
    await flush();
    expect(idle).toBe(false);
    running.resolve('finished');
    await expect(started).resolves.toBe('finished');
    await flush();
    expect(idle).toBe(true);
    lane.resume();
    await expect(lane.run(async () => 'again')).resolves.toBe('again');
  });

  it('is not idle before what a dropped task gives back has settled, however that ends', async () => {
    const lane = createReleaseNotificationLane();
    const returning = deferred();
    lane.pause();
    lane.run(async () => {}, { onDrop: () => returning.promise }).catch(() => {});
    lane.run(async () => {}, { onDrop: async () => { throw new Error('lost'); } }).catch(() => {});
    let idle = false;
    lane.waitForIdle().then(() => { idle = true; });
    await flush();
    expect([idle, lane.isIdle()]).toEqual([false, false]);
    returning.resolve();
    await flush();
    expect([idle, lane.isIdle()]).toEqual([true, true]);
  });
});

describe('release notification runtime', () => {
  let core;
  let transports;
  let runtime;
  let logged;

  function build({ env = FULL_ENV, autoResult = null, client } = {}) {
    transports = createFakeTransports({ autoResult });
    logged = [];
    const log = (entry) => { logged.push(entry); };
    let ids = 0;
    runtime = createReleaseNotificationRuntime({
      transportConfig: transportConfig(env),
      client: client === undefined ? core.client : client,
      applicationLogger: { info: log, warn: log, error: log },
      now: () => new Date('2026-06-10T12:00:00.000Z'),
      generateId: () => { ids += 1; return `generated-${ids}`; },
      senderFactories: transports.factories,
    });
    return runtime;
  }

  beforeEach(() => { core = createNotificationClientDouble(); });

  describe('channel status and destinations', () => {
    it('reports readiness and sanitized summaries without any secret', () => {
      const status = build().settings.getChannelStatus({ emailRecipient: 'me@example.test' });
      expect(status.email).toEqual({
        readiness: { ready: true, reason: null, authConfigured: true },
        summary: { host: 'smtp.example.test', port: 587, security: 'starttls', sender: 'cc@example.test', credentialsConfigured: true },
      });
      expect(status.ntfy.summary).toEqual({ origin: 'https://ntfy.example.test', topicConfigured: true, tokenConfigured: true });
      expect(status.gotify.summary).toEqual({ origin: 'https://gotify.example.test', tokenConfigured: true });
      expect(status.webhook.summary).toEqual({ origin: 'https://hooks.example.test', endpointConfigured: true, tokenConfigured: true });
      for (const channel of CHANNELS) expect(status[channel].readiness.ready).toBe(true);
      for (const secret of Object.values(SECRETS)) expect(JSON.stringify(status)).not.toContain(secret);
    });

    it('reports email as not ready until a recipient is chosen, and every channel without configuration', () => {
      expect(build().settings.getChannelStatus({ emailRecipient: null }).email.readiness)
        .toEqual({ ready: false, reason: 'missing_recipient', authConfigured: true });
      const status = build({ env: {} }).settings.getChannelStatus({ emailRecipient: 'me@example.test' });
      expect(CHANNELS.map((channel) => status[channel].readiness.reason))
        .toEqual(['missing_host', 'missing_server', 'missing_server', 'missing_endpoint']);
      expect(runtime.resolveDestinations('me@example.test')).toEqual({});
    });

    it('turns malformed values into not-ready channels without leaking them', () => {
      build({
        env: {
          ...FULL_ENV,
          RELEASE_NOTIFICATIONS_SMTP_PORT: 'not-a-port',
          RELEASE_NOTIFICATIONS_NTFY_URL: `ftp://${SECRETS.ntfyToken}.example.test`,
          RELEASE_NOTIFICATIONS_WEBHOOK_URL: `https://u:${SECRETS.webhookToken}@hooks.example.test${SECRETS.webhookPath}`,
        },
      });
      const status = runtime.settings.getChannelStatus({ emailRecipient: 'me@example.test' });
      expect([status.email, status.ntfy, status.webhook].map(({ readiness }) => readiness.ready)).toEqual([false, false, false]);
      for (const secret of Object.values(SECRETS)) expect(JSON.stringify(status)).not.toContain(secret);
      expect(Object.keys(runtime.resolveDestinations('me@example.test'))).toEqual(['gotify']);
    });

    it('identifies destinations by where they send, with the port the sender uses', () => {
      build({ env: { ...FULL_ENV, RELEASE_NOTIFICATIONS_SMTP_SECURITY: 'tls' } });
      expect(runtime.resolveDestinations('me@example.test').email).toBe(computeDestinationIdentity('email', {
        host: 'smtp.example.test', port: 465, from: 'cc@example.test', to: 'me@example.test',
      }));
      const before = build().resolveDestinations(null);
      const rotated = build({
        env: { ...FULL_ENV, RELEASE_NOTIFICATIONS_NTFY_TOKEN: 'tk_other', RELEASE_NOTIFICATIONS_GOTIFY_TOKEN: 'Other.1' },
      }).resolveDestinations(null);
      expect(rotated.ntfy).toBe(before.ntfy);
      expect(rotated.gotify).not.toBe(before.gotify);
    });

    it('rebuilds the SMTP sender only for another recipient', () => {
      build();
      runtime.settings.getChannelStatus({ emailRecipient: 'a@example.test' });
      runtime.settings.getChannelStatus({ emailRecipient: 'a@example.test' });
      runtime.settings.getChannelStatus({ emailRecipient: 'b@example.test' });
      expect(transports.configs.email.map(({ to }) => to)).toEqual(['a@example.test', 'b@example.test']);
    });
  });

  describe('Send Test', () => {
    it('sends a fresh payload through only that lane, records its outcome and asks nothing else of Core', async () => {
      build({ autoResult: { outcome: 'accepted', response: SECRETS.ntfyToken } });
      const record = vi.fn(async () => {});
      await expect(runtime.settings.sendTest('ntfy', { record })).resolves.toEqual({ outcome: 'accepted' });
      expect(transports.sends).toHaveLength(1);
      expect(transports.sends[0]).toMatchObject({ channel: 'ntfy', payload: { type: 'notification.test', eventId: 'generated-2' }, context: { deliveryId: 'generated-1' } });
      expect(record).toHaveBeenCalledExactlyOnceWith({ outcome: 'accepted' });
      expect(core.calls).toEqual([]);
    });

    it('returns only normalized fields, also of a sender that throws or a channel that is not ready', async () => {
      build({ autoResult: { outcome: 'transient_failure', failureCode: 'rate_limited', retryAfterMs: 5000, body: 'x' } });
      await expect(runtime.settings.sendTest('gotify')).resolves.toEqual({ outcome: 'transient_failure', failureCode: 'rate_limited' });
      build({ autoResult: () => { throw new Error(SECRETS.webhookToken); } });
      await expect(runtime.settings.sendTest('webhook')).resolves.toEqual({ outcome: 'transient_failure', failureCode: 'unexpected_error' });
      await expect(runtime.settings.sendTest('email')).resolves.toEqual({ outcome: 'permanent_failure', failureCode: 'invalid_configuration' });
      expect(transports.sendsFor('email')).toHaveLength(0);
      await expect(runtime.settings.sendTest('pager')).rejects.toBeInstanceOf(TypeError);
    });

    it('tells the outcome although recording it failed', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const record = async () => { throw new Error('unavailable'); };
      await expect(runtime.settings.sendTest('ntfy', { record })).resolves.toEqual({ outcome: 'accepted' });
      expect(logged.map(({ event }) => event)).toEqual(['release_notifications.recent_result.failed']);
    });

    it('shares its lane with scheduled work and is awaited, with its recording, by a pause', async () => {
      build();
      core.queue('ntfy');
      await runtime.runCycle();
      await flush();
      expect(transports.sendsFor('ntfy')).toHaveLength(1);
      const recording = deferred();
      const testing = runtime.settings.sendTest('ntfy', { record: () => recording.promise });
      await flush();
      expect(transports.sendsFor('ntfy')).toHaveLength(1);
      transports.sends[0].resolve({ outcome: 'accepted' });
      await flush();
      expect(transports.sendsFor('ntfy')).toHaveLength(2);
      const pause = runtime.pauseForMaintenance();
      let idle = false;
      pause.waitForIdle().then(() => { idle = true; });
      transports.sends[1].resolve({ outcome: 'accepted' });
      await flush();
      expect(idle).toBe(false);
      recording.resolve();
      await testing;
      await flush();
      expect(idle).toBe(true);
    });

    it('sends and records nothing while paused or stopped', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const record = vi.fn();
      const pause = runtime.pauseForMaintenance();
      const refused = { outcome: 'transient_failure', failureCode: 'unexpected_error', sent: false };
      await expect(runtime.settings.sendTest('ntfy', { record })).resolves.toEqual(refused);
      pause.release();
      runtime.stop();
      await expect(runtime.settings.sendTest('ntfy', { record })).resolves.toEqual(refused);
      expect([transports.sends.length, record.mock.calls.length]).toEqual([0, 0]);
    });

    it('is all the Settings pages are given: nothing there reads, claims or settles', () => {
      expect(Object.keys(build().settings).sort()).toEqual(['getChannelStatus', 'getEffectiveTimeZone', 'sendTest']);
    });
  });

  describe('scheduled cycles', () => {
    it('does nothing while notifications are disabled or without a Core', async () => {
      core.enabled = false;
      await expect(build().runCycle()).resolves.toEqual({ skipped: true, reason: 'disabled' });
      // Destinations that changed meanwhile are settled even then.
      expect(core.calls.map(([name]) => name)).toEqual(['configuration', 'reconcile']);
      await runtime.runCycle();
      expect(core.count('reconcile')).toBe(1);
      await expect(build({ client: null }).runCycle()).resolves.toEqual({ skipped: true, reason: 'unavailable' });
    });

    it('claims, checks right before the send, sends, completes and records, for one generation', async () => {
      build();
      const delivery = core.queue('webhook');
      await expect(runtime.runCycle()).resolves.toEqual({ skipped: false, materialized: 0, claimed: 1, priorityBacklog: false });
      await flush();
      expect(core.calls[0]).toEqual(['configuration', effectiveTimeZone()]);
      const [, asked] = core.calls.find(([name]) => name === 'materializeUrgent');
      expect(asked).toMatchObject({ timeZone: effectiveTimeZone(), baseUrl: 'https://cc.example.test/app' });
      expect(core.calls.at(-1)[0]).toBe('check');
      expect(transports.sends).toHaveLength(1);
      expect(transports.sends[0]).toMatchObject({ payload: { eventId: 'e-d1' }, context: { deliveryId: delivery } });
      // Nothing is asked of Core, and nothing is held there, while it sends.
      const before = core.calls.length;
      await flush();
      expect(core.calls).toHaveLength(before);
      transports.sends[0].resolve({ outcome: 'transient_failure', failureCode: 'timeout', retryAfterMs: 90_000, headers: 'x' });
      await runtime.waitForIdle();
      expect(core.calls.slice(before)).toEqual([
        ['complete', delivery, { outcome: 'transient_failure', failureCode: 'timeout', retryAfterMs: 90_000 }],
        ['recordResult', 'webhook'],
      ]);
      // The retry told is Core's, not the provider's.
      expect(core.results).toEqual([{
        channel: 'webhook', outcome: 'transient_failure', failureCode: 'timeout', retryAfterMs: 90_000, nextAttemptAt: '2026-06-10T12:01:00.000Z',
      }]);
    });

    it('never tells Core an address, a token or a provider answer', async () => {
      build({ autoResult: (channel) => { if (channel === 'ntfy') throw new Error(SECRETS.ntfyToken); return { outcome: 'accepted', response: SECRETS.gotifyToken }; } });
      for (const channel of CHANNELS) core.queue(channel);
      await runtime.runCycle();
      await runtime.waitForIdle();
      expect(core.count('reconcile')).toBe(1);
      expect(transports.sends).toHaveLength(4);
      const told = JSON.stringify([core.calls, core.results, logged]);
      for (const secret of [...Object.values(SECRETS), 'smtp.example.test', 'hooks.example.test', 'ntfy.example.test']) expect(told).not.toContain(secret);
    });

    it('reads a long payload before its check, and sends nothing once the claim is another\'s', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('ntfy', { long: true, payload: { eventId: 'long' } });
      const lost = core.queue('gotify', { long: true });
      const reading = core.hold('payload');
      await runtime.runCycle();
      await flush();
      core.of(lost).claim = 'another';
      reading.release();
      await runtime.waitForIdle();
      expect(transports.sends.map(({ payload }) => payload)).toEqual([{ eventId: 'long' }]);
      const asked = core.calls.filter(([, delivery]) => delivery === 'd1').map(([name]) => name);
      expect(asked).toEqual(['payload', 'check', 'complete']);
      expect(core.count('relinquish')).toBe(0);
    });

    it('sends nothing Core refuses, and gives back only what nothing was sent for', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const codes = ['schedule_changed', 'stale_claim', 'claim_expired', 'destination_unavailable'];
      const queued = codes.map((code, index) => {
        const delivery = core.queue(CHANNELS[index]);
        core.refuse(delivery, code, code === 'schedule_changed');
        return delivery;
      });
      await runtime.runCycle();
      await runtime.waitForIdle();
      expect(transports.sends).toHaveLength(0);
      expect(core.calls.filter(([name]) => name === 'relinquish').map(([, delivery]) => delivery)).toEqual(queued.slice(2));
      expect(core.of(queued[2])).toMatchObject({ state: 'pending', attempt: 0 });
      expect(core.results).toEqual([]);
    });

    it('gives a claim back when Core cannot be asked before the send, and keeps an attempt that was made', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const unsent = core.queue('ntfy');
      core.fail('check');
      await runtime.runCycle();
      await runtime.waitForIdle();
      expect([transports.sends.length, core.of(unsent).state]).toEqual([0, 'pending']);
      core.recover('check');
      core.fail('complete');
      await runtime.runCycle();
      await runtime.waitForIdle();
      // Sent, but not settled: its lease bounds that, and nothing pretends it was not sent.
      expect([transports.sends.length, core.of(unsent).state, core.count('relinquish')]).toEqual([1, 'sending', 1]);
      expect(logged.map(({ event }) => event)).toEqual(['release_notifications.delivery.failed', 'release_notifications.delivery.failed']);
    });

    it('uses the recipient stored when it sends, not when it claimed', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('email');
      const claiming = core.hold('claim');
      const cycle = runtime.runCycle();
      await flush();
      core.emailRecipient = 'new@example.test';
      claiming.release();
      await cycle;
      await runtime.waitForIdle();
      const [, , destinations] = core.calls.find(([name]) => name === 'check');
      expect(destinations.email).toBe(runtime.resolveDestinations('new@example.test').email);
      expect(transports.configs.email.at(-1).to).toBe('new@example.test');
    });

    it('takes no authority of a web request it happens to run beside', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('ntfy');
      const authorize = vi.fn();
      await runWithRequestAuthority(authorize, () => runtime.runCycle());
      await runtime.waitForIdle();
      expect(authorize).not.toHaveBeenCalled();
    });

    it('lets every other channel progress while one is slow', async () => {
      build({ autoResult: (channel) => (channel === 'email' ? undefined : { outcome: 'accepted' }) });
      for (let index = 0; index < 3; index += 1) for (const channel of CHANNELS) core.queue(channel);
      await runtime.runCycle();
      await flush(80);
      expect(CHANNELS.map((channel) => transports.sendsFor(channel).length)).toEqual([1, 3, 3, 3]);
      core.queue('ntfy');
      await runtime.runCycle();
      await flush();
      // The busy lane is not claimed for again.
      expect(core.calls.filter(([name, channel]) => name === 'claim' && channel === 'email')).toHaveLength(1);
      expect(transports.sendsFor('ntfy')).toHaveLength(4);
      for (let index = 0; index < 3; index += 1) {
        transports.sendsFor('email')[index].resolve({ outcome: 'accepted' });
        await flush();
      }
      await runtime.waitForIdle();
      expect(new Set(core.states())).toEqual(new Set(['accepted']));
    });

    it('asks only for channels that are ready', async () => {
      build();
      transports.unready.add('gotify');
      core.emailRecipient = null;
      await runtime.runCycle();
      expect(core.calls.filter(([name]) => name === 'claim').map(([, channel]) => channel)).toEqual(['ntfy', 'webhook']);
    });

    it('pages what will not wait up to its budget, and sweeps one page, except in a continuation', async () => {
      build();
      core.urgent = Array.from({ length: 7 }, () => ({ created: 100, more: true }));
      core.pages = [{ created: 2, next: 500 }, { next: 1000 }, { next: 0 }];
      await expect(runtime.runCycle()).resolves.toMatchObject({ materialized: 502, priorityBacklog: true });
      expect(core.count('materializeUrgent')).toBe(TIME_CRITICAL_PAGES_PER_CYCLE);
      await expect(runtime.runCycle({ continuation: true })).resolves.toMatchObject({ materialized: 200, priorityBacklog: false });
      expect(core.count('materializePage')).toBe(1);
      for (let cycle = 0; cycle < 3; cycle += 1) await runtime.runCycle();
      expect(core.calls.filter(([name]) => name === 'materializePage').map(([, after]) => after)).toEqual([0, 500, 1000, 0]);
    });

    it('keeps the sweep position when a page fails, and starts anew in another database', async () => {
      build();
      core.pages = [{ next: 500 }];
      await runtime.runCycle();
      core.fail('materializePage');
      await expect(runtime.runCycle()).rejects.toThrow();
      core.recover('materializePage');
      core.pages = [{ next: 1000 }];
      await runtime.runCycle();
      core.generation = 'g2';
      await runtime.runCycle();
      expect(core.calls.filter(([name]) => name === 'materializePage').map(([, after]) => after)).toEqual([0, 500, 500, 0]);
    });

    it('tells once that something can never be delivered', async () => {
      build();
      core.undeliverable = 1;
      await runtime.runCycle();
      await runtime.runCycle();
      expect(logged).toEqual([expect.objectContaining({ event: 'release_notifications.undeliverable', context: { count: 1 } })]);
    });
  });

  describe('claim waves', () => {
    function schedule() {
      const timers = [];
      const scheduler = createReleaseNotificationScheduler({
        runCycle: (options) => runtime.runCycle(options),
        setTimeoutFn: (fn, delay) => { const timer = { fn, delay }; timers.push(timer); return timer; },
        clearTimeoutFn: (timer) => { const at = timers.indexOf(timer); if (at >= 0) timers.splice(at, 1); },
        setIntervalFn: () => ({}),
        clearIntervalFn: () => {},
      });
      return {
        scheduler,
        timers,
        async fire() {
          const [timer] = timers.splice(0, 1);
          expect(timer.delay).toBe(RELEASE_NOTIFICATION_CONTINUATION_DELAY_MS);
          timer.fn();
          await scheduler.waitForIdle();
          await runtime.waitForIdle();
          await flush();
        },
      };
    }

    it('claims 5 + 5 + 2 of twelve due deliveries, each wave once its lane has drained', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const { scheduler, timers, fire } = schedule();
      for (let index = 0; index < 12; index += 1) core.queue('ntfy');
      await scheduler.runCycle();
      await runtime.waitForIdle();
      await flush();
      expect([transports.sends.length, timers.length]).toEqual([5, 1]);
      await fire();
      expect([transports.sends.length, timers.length]).toEqual([10, 1]);
      await fire();
      expect([transports.sends.length, timers.length]).toEqual([12, 0]);
      // A continuation sweeps nothing.
      expect(core.count('materializePage')).toBe(1);
    });

    it('asks for one continuation for lanes that drain together, and none after it stopped', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const { scheduler, timers } = schedule();
      for (let index = 0; index < 6; index += 1) { core.queue('ntfy'); core.queue('webhook'); }
      await scheduler.runCycle();
      await runtime.waitForIdle();
      await flush();
      expect(timers).toHaveLength(1);
      scheduler.stop();
      expect(timers).toHaveLength(0);
    });

    it('continues at once after a page that only cleared stale rows', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      const { scheduler, timers, fire } = schedule();
      for (let index = 0; index < 6; index += 1) core.of(core.queue('ntfy')).stale = index < 5;
      await scheduler.runCycle();
      await flush();
      expect([transports.sends.length, timers.length]).toEqual([0, 1]);
      await fire();
      expect([transports.sends.length, timers.length]).toEqual([1, 0]);
    });

    it('does not spin when a whole wave was given back', async () => {
      build();
      const { scheduler, timers } = schedule();
      for (let index = 0; index < 6; index += 1) core.refuse(core.queue('ntfy'), 'destination_unavailable');
      await scheduler.runCycle();
      await runtime.waitForIdle();
      await flush();
      expect([core.count('relinquish'), timers.length]).toEqual([5, 0]);
    });
  });

  describe('maintenance and shutdown', () => {
    it('drains the running send with its settlement and gives back every claim that was still queued', async () => {
      build();
      for (let index = 0; index < 3; index += 1) core.queue('ntfy');
      await runtime.runCycle();
      await flush();
      expect(transports.sends).toHaveLength(1);
      const returning = core.hold('relinquish');
      const settling = core.hold('complete');
      const pause = runtime.pauseForMaintenance();
      let idle = false;
      pause.waitForIdle().then(() => { idle = true; });
      transports.sends[0].resolve({ outcome: 'accepted' });
      await flush();
      expect([idle, runtime.isIdle()]).toEqual([false, false]);
      settling.release();
      await flush();
      // The send is settled; the claims given back are still under way.
      expect([idle, core.states()[0]]).toEqual([false, 'accepted']);
      returning.release();
      await flush();
      expect([idle, runtime.isIdle()]).toEqual([true, true]);
      expect(core.states()).toEqual(['accepted', 'pending', 'pending']);
      expect(core.deliveries.map(({ attempt }) => attempt)).toEqual([1, 0, 0]);
    });

    it.each(['configuration', 'materializeUrgent', 'materializePage', 'claim', 'recordResult'])('awaits a request to Core under way (%s) and asks for nothing new', async (name) => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('ntfy');
      core.queue('webhook');
      const holding = core.hold(name);
      runtime.runCycle();
      await flush();
      const pause = runtime.pauseForMaintenance();
      let idle = false;
      pause.waitForIdle().then(() => { idle = true; });
      await flush();
      expect([idle, runtime.isIdle()]).toEqual([false, false]);
      const asked = core.calls.length;
      holding.release();
      await flush();
      expect(idle).toBe(true);
      const after = core.calls.slice(asked).map(([called]) => called);
      expect(after.filter((called) => !['relinquish', 'complete', 'recordResult'].includes(called))).toEqual([]);
      // Nothing is left claimed: sent and settled, or given back.
      expect(core.states().filter((state) => state === 'sending')).toEqual([]);
      await expect(runtime.runCycle()).resolves.toEqual({ skipped: true, reason: 'paused' });
    });

    it('sends nothing for a claim whose lane reached it only after the pause began', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('email');
      const reading = core.hold('check');
      await runtime.runCycle();
      core.refuse('d1', 'claim_expired');
      const pause = runtime.pauseForMaintenance();
      reading.release();
      await pause.waitForIdle();
      expect([transports.sends.length, core.states()]).toEqual([0, ['pending']]);
    });

    it('settles changed destinations before anything else once the last pause ends', async () => {
      build();
      await runtime.runCycle();
      expect(core.count('reconcile')).toBe(1);
      const first = runtime.pauseForMaintenance();
      const second = runtime.pauseForMaintenance();
      first.release();
      first.release();
      expect(runtime.isAdmitting()).toBe(false);
      core.generation = 'g2';
      const reconciling = core.hold('reconcile');
      const before = core.calls.length;
      second.release();
      // Resuming begins nothing by itself.
      expect([runtime.isAdmitting(), runtime.isIdle()]).toEqual([true, true]);
      const cycle = runtime.runCycle();
      await flush();
      expect(core.calls.slice(before).map(([name]) => name)).toEqual(['configuration', 'reconcile']);
      reconciling.release();
      await cycle;
      expect(core.count('materializePage')).toBe(2);
    });

    it('settles nothing of a claim in another database', async () => {
      build();
      core.queue('ntfy');
      await runtime.runCycle();
      await flush();
      core.generation = 'g2';
      transports.sends[0].resolve({ outcome: 'accepted' });
      await runtime.waitForIdle();
      expect([core.states(), core.results]).toEqual([['sending'], []]);
      expect(core.count('recordResult')).toBe(0);
      expect(logged.at(-1)).toMatchObject({ event: 'release_notifications.delivery.failed', context: { errorName: NotificationRefusal.name } });
    });

    it('begins nothing before changed destinations are settled, and tries that again', async () => {
      build({ autoResult: { outcome: 'accepted' } });
      core.queue('ntfy');
      core.fail('reconcile');
      await expect(runtime.runCycle()).rejects.toThrow();
      expect(core.states()).toEqual(['pending']);
      core.recover('reconcile');
      await runtime.runCycle();
      await runtime.waitForIdle();
      expect([core.states(), core.count('reconcile')]).toEqual([['accepted'], 2]);
    });

    it('returns queued claims and admits nothing after it stopped', async () => {
      build();
      for (let index = 0; index < 2; index += 1) core.queue('ntfy');
      await runtime.runCycle();
      await flush();
      runtime.stop();
      transports.sends[0].resolve({ outcome: 'accepted' });
      await runtime.waitForIdle();
      expect(core.states()).toEqual(['accepted', 'pending']);
      await expect(runtime.runCycle()).resolves.toEqual({ skipped: true, reason: 'paused' });
    });
  });
});
