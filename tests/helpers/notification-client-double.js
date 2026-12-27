/**
 * A scripted stand-in of the notification client (src/native/notification-client.js)
 * for tests of what the runtime does around Core: when it asks, in what order,
 * and what it waits for. It keeps queued deliveries and their claims, and
 * decides nothing about releases, schedules or staleness: those are Core's, and
 * are tested there (persistence/notifications/tests.rs) and over a real worker
 * (release-notification-integration.test.js).
 *
 * Every request is recorded in `calls` and answered in a later turn of the
 * event loop, as Core's is. `hold(name)` keeps the answers of one kind of
 * request until its `release()`.
 */
import { NotificationOperationError, NotificationRefusal } from '../../src/native/notification-client.js';

const CLAIMS = 5;

export function createNotificationClientDouble({ enabled = true, emailRecipient = 'me@example.test' } = {}) {
  const calls = [];
  const deliveries = [];
  const held = new Map();
  const failing = new Map();
  // Answers of the next checks, by delivery: `{ code, cancelled }`.
  const refusals = new Map();
  let claims = 0;
  const double = {
    calls,
    deliveries,
    results: [],
    generation: 'g1',
    enabled,
    emailRecipient,
    /** What each pass over releases that will not wait answers, then nothing more. */
    urgent: [],
    /** Likewise each page of the sweep; without one the sweep ends. */
    pages: [],

    /** Queues a delivery that is due: `{ long }` for a payload that does not come with its check. */
    queue(channel, { long = false, payload = null } = {}) {
      const delivery = `d${deliveries.length + 1}`;
      deliveries.push({
        delivery, channel, long, state: 'pending', attempt: 0, claim: null, payload: payload ?? { eventId: `e-${delivery}` },
      });
      return delivery;
    },
    of: (delivery) => deliveries.find((each) => each.delivery === delivery),
    states: () => deliveries.map(({ state }) => state),
    count: (name) => calls.filter(([called]) => called === name).length,
    refuse(delivery, code, cancelled = false) { refusals.set(delivery, { code, cancelled }); },
    fail(name, error = new NotificationOperationError(name)) { failing.set(name, error); },
    recover(name) { failing.delete(name); },
    hold(name) {
      let release;
      const until = new Promise((resolve) => { release = resolve; });
      held.set(name, until);
      return { release() { held.delete(name); release(); } };
    },
  };

  async function asked(name, generation, ...given) {
    calls.push([name, ...given]);
    await new Promise((resolve) => { setImmediate(resolve); });
    await held.get(name);
    if (failing.has(name)) throw failing.get(name);
    if (generation !== null && generation !== double.generation) throw new NotificationRefusal(name, 'stale_generation');
  }
  const claimedAs = ({ delivery, claim }) => {
    const found = double.of(delivery);
    return found?.state === 'sending' && found.claim === claim ? found : null;
  };
  const made = (page) => ({ created: 0, scanned: 0, more: false, next: 0, undeliverable: 0, ...page });

  double.client = Object.freeze({
    async configuration(timeZone) {
      await asked('configuration', null, timeZone);
      return { generation: double.generation, enabled: double.enabled, emailRecipient: double.emailRecipient, timeZone };
    },
    async reconcile(generation, destinations) {
      await asked('reconcile', generation, destinations);
      return { cancelled: { email: 0, ntfy: 0, gotify: 0, webhook: 0 }, returned: 0 };
    },
    async materializeUrgent(generation, runtime) {
      await asked('materializeUrgent', generation, runtime);
      return made(double.urgent.shift());
    },
    async materializePage(generation, runtime, after) {
      await asked('materializePage', generation, after);
      return made(double.pages.shift());
    },
    async claim(generation, runtime, channel) {
      await asked('claim', generation, channel);
      const due = deliveries.filter((each) => each.channel === channel && each.state === 'pending');
      const page = due.slice(0, CLAIMS);
      let cleared = 0;
      const taken = [];
      for (const each of page) {
        if (each.stale) {
          each.state = 'cancelled';
          cleared += 1;
          continue;
        }
        claims += 1;
        Object.assign(each, { state: 'sending', claim: `c${claims}`, attempt: each.attempt + 1 });
        taken.push({ delivery: each.delivery, claim: each.claim, attempt: each.attempt, inline: !each.long });
      }
      return { claims: taken, cleared, more: page.length === CLAIMS, undeliverable: double.undeliverable ?? 0 };
    },
    async payload(generation, claim) {
      await asked('payload', generation, claim.delivery);
      return claimedAs(claim)?.payload ?? null;
    },
    async check(generation, claim, { destinations }) {
      await asked('check', generation, claim.delivery, destinations);
      const found = claimedAs(claim);
      if (!found) return { valid: false, code: 'stale_claim', cancelled: false };
      const refused = refusals.get(claim.delivery);
      if (refused) {
        refusals.delete(claim.delivery);
        if (refused.cancelled) Object.assign(found, { state: 'cancelled', claim: null });
        return { valid: false, ...refused };
      }
      if (!destinations[found.channel]) return { valid: false, code: 'destination_unavailable', cancelled: false };
      return { valid: true, payload: found.long ? null : found.payload };
    },
    async relinquish(generation, claim) {
      await asked('relinquish', generation, claim.delivery);
      const found = claimedAs(claim);
      if (found) Object.assign(found, { state: 'pending', claim: null, attempt: found.attempt - 1 });
      return found !== null;
    },
    async complete(generation, claim, result) {
      await asked('complete', generation, claim.delivery, result);
      const found = claimedAs(claim);
      if (!found) return { applied: false, state: null, next_attempt_at: null };
      const again = result.outcome === 'transient_failure';
      Object.assign(found, { state: { accepted: 'accepted', permanent_failure: 'failed' }[result.outcome] ?? 'waiting', claim: null });
      return { applied: true, state: again ? 'pending' : found.state, next_attempt_at: again ? '2026-06-10T12:01:00.000Z' : null };
    },
    async recordResult(generation, channel, result, nextAttemptAt) {
      await asked('recordResult', generation, channel);
      double.results.push({ channel, ...result, nextAttemptAt });
    },
  });
  return double;
}
