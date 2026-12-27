import express from 'express';
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { RELEASE_NOTIFICATION_CHANNELS } from '../services/release-notification-channels.js';
import {
  DURATION_UNITS,
  ENABLE_REQUIRES_READY_CHANNEL_MESSAGE,
  isValidTimeZone,
  mapCoreErrors,
  normalizeChannelStatus,
  parseSubmittedPreferences,
  presentChannels,
  presentDateOnlyExample,
  presentNotReadyTestFeedback,
  presentTestFeedback,
  unavailableChannelStatus,
  valuesFromSettings,
} from '../services/release-notification-settings-presenter.js';
import { asyncRoute } from './async-route.js';

export const RELEASE_NOTIFICATION_SETTINGS_PATH = '/settings/release-notifications';

const NOTICES = Object.freeze({
  saved: { variant: 'success', text: 'Release notification settings saved.' },
});

function createNotFound() {
  const err = new Error('Not found');
  err.status = 404;
  return err;
}

/**
 * Settings → Release Notifications.
 *
 * Everything read or saved here is asked of CreatorCrate Core under the
 * request's own authority: the page is a read, and saving and recording a test
 * are changes with the request's verified CSRF evidence. Core decides what can
 * be saved, which channels start anew and what is cancelled with it. The
 * application's own notification work cannot be asked for from here.
 *
 * Transport configuration is never read here either: `channels` supplies
 * already-safe status (getChannelStatus), the effective time zone
 * (getEffectiveTimeZone), and a lifecycle-aware test action (sendTest) that
 * runs on the channel's delivery lane.
 *
 * @param {object} deps
 * @param {string} deps.appName
 * @param {{ read: Function, save: Function, recordTest: Function }} deps.notifications -
 *   the request-bound reads and changes (catalogue-client.js, catalogue-changes.js)
 * @param {object} deps.channels - `settings` of the notification runtime
 */
export function createReleaseNotificationSettingsRouter({
  appName, notifications, channels: transports, applicationLogger = null,
} = {}) {
  for (const name of ['read', 'save', 'recordTest']) {
    if (typeof notifications?.[name] !== 'function') throw new Error(`createReleaseNotificationSettingsRouter requires notifications.${name}.`);
  }
  for (const name of ['getChannelStatus', 'getEffectiveTimeZone', 'sendTest']) {
    if (typeof transports?.[name] !== 'function') throw new Error(`createReleaseNotificationSettingsRouter requires channels.${name}.`);
  }

  const router = express.Router();

  /**
   * Readiness is evaluated against a recipient because the email transport's
   * destination address is a stored preference, not deployment config.
   */
  function readChannelStatus(emailRecipient) {
    try {
      return normalizeChannelStatus(transports.getChannelStatus({ emailRecipient }));
    } catch {
      return unavailableChannelStatus();
    }
  }

  // `stored` is one snapshot of what Core holds (`notifications.read`).
  function renderPage(res, stored, {
    status = 200, values = valuesFromSettings(stored.settings), errors = {}, notice = null, testFeedback = null,
  } = {}) {
    const { settings, results, example } = stored;
    const clockFormat = res.locals.clockFormat === '12h' ? '12h' : '24h';
    const channels = presentChannels({
      settings, values, status: readChannelStatus(settings.emailRecipient), recentResults: results, testFeedback, clockFormat,
    });
    const timeZone = transports.getEffectiveTimeZone();
    res.status(status).render('settings/release-notifications.njk', {
      appName,
      notice,
      values,
      errors,
      errorMessages: Object.values(errors),
      channels,
      saved: {
        enabled: settings.enabled,
        hasReadyDestination: channels.some((channel) => channel.savedSelected && channel.ready),
      },
      durationUnits: DURATION_UNITS,
      timeZone: isValidTimeZone(timeZone) ? timeZone : null,
      dateOnlyExample: presentDateOnlyExample(example, clockFormat),
      clockFormat,
    });
  }

  router.get('/', asyncRoute(async (req, res) => {
    const code = typeof req.query.notice === 'string' ? req.query.notice : '';
    renderPage(res, await notifications.read(), { notice: Object.hasOwn(NOTICES, code) ? NOTICES[code] : null });
  }));

  router.post('/', asyncRoute(async (req, res) => {
    const { input, values, minutes, errors: formErrors } = parseSubmittedPreferences(req.body);
    const rerender = async (errors) => renderPage(res, await notifications.read(), { status: 422, values, errors });
    if (Object.keys(formErrors).length > 0) {
      await rerender(formErrors);
      return;
    }
    const status = readChannelStatus(input.emailRecipient || null);
    const ready = RELEASE_NOTIFICATION_CHANNELS.filter((channel) => status[channel].readiness.ready);
    let saved;
    let refusal = null;
    try {
      saved = await notifications.save(input, ready);
    } catch (err) {
      if (!(err instanceof CatalogueChangeRefusal)) throw err;
      refusal = err;
    }
    if (refusal !== null) {
      const errors = mapCoreErrors(refusal.fields, minutes);
      await rerender(refusal.code === 'RELEASE_NOTIFICATIONS_NOT_READY' ? { ...errors, enabled: ENABLE_REQUIRES_READY_CHANNEL_MESSAGE } : errors);
      return;
    }
    try {
      applicationLogger?.info?.({
        event: 'settings.release_notifications.updated',
        kind: 'activity',
        subsystem: 'settings',
        message: 'Release notification settings updated.',
        context: { enabled: saved.enabled, channels: saved.enabledChannels.join(',') },
      });
    } catch {
      // Activity logging must never alter a completed Settings mutation.
    }
    res.redirect(`${RELEASE_NOTIFICATION_SETTINGS_PATH}?notice=saved`);
  }));

  router.post('/channels/:channel/test', asyncRoute(async (req, res) => {
    const { channel } = req.params;
    // Fixed allowlist: the path segment is never used to look anything up
    // dynamically.
    if (!RELEASE_NOTIFICATION_CHANNELS.includes(channel)) throw createNotFound();

    const stored = await notifications.read();
    const { emailRecipient } = stored.settings;
    const { readiness } = readChannelStatus(emailRecipient)[channel];
    if (!readiness.ready) {
      renderPage(res, stored, { status: 409, testFeedback: { channel, ...presentNotReadyTestFeedback(channel, readiness) } });
      return;
    }

    let outcome;
    try {
      outcome = await transports.sendTest(channel, {
        emailRecipient, record: (result) => notifications.recordTest(stored.generation, channel, result),
      });
    } catch {
      // Transport errors may carry provider text; only a fixed code is kept.
      outcome = { outcome: 'permanent_failure', failureCode: 'unexpected_error' };
    }
    // Told from the page as it was and this attempt: a Restore that waited for
    // the test may have begun, and what it did is known without another read.
    const latest = {
      at: new Date().toISOString(), kind: 'test', state: outcome.outcome === 'accepted' ? 'accepted' : 'failed', code: outcome.failureCode ?? null, nextRetryAt: null,
    };
    const results = outcome.sent === false ? stored.results : { ...stored.results, [channel]: latest };
    renderPage(res, { ...stored, results }, { testFeedback: { channel, ...presentTestFeedback(channel, outcome) } });
  }));

  return router;
}
