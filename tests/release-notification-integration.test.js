/**
 * Release notifications wired into the real application context over a real
 * CreatorCrate Core: Settings mounting and navigation, CSRF, Send Test through
 * the runtime lane and the real ntfy sender (fetch stubbed), scheduled
 * delivery with release links, what a change of a release or a project
 * cancels, independence of a slow channel, and pause, drain and generation
 * fencing around a live restore.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createApplicationContext } from './helpers/app.js';
import { createConfig } from '../src/config.js';
import { closeDatabase } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createNotificationClient } from '../src/native/notification-client.js';
import { effectiveTimeZone, formatLocalDate, formatLocalTime } from '../src/util/date.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { extractCsrfToken } from './helpers/auth.js';
import { openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const BASE = '/settings/release-notifications';
const CHANNELS = ['email', 'ntfy', 'gotify', 'webhook'];
const MINUTE = 60_000;
const NTFY_TOKEN = 'tk_integration_secret_4471';
const ENV = {
  RELEASE_NOTIFICATIONS_BASE_URL: 'https://cc.example.test/app',
  RELEASE_NOTIFICATIONS_NTFY_URL: 'https://ntfy.example.test',
  RELEASE_NOTIFICATIONS_NTFY_TOPIC: 'releases',
  RELEASE_NOTIFICATIONS_NTFY_TOKEN: NTFY_TOKEN,
  RELEASE_NOTIFICATIONS_WEBHOOK_URL: 'https://hooks.example.test/in',
};

function deferred() {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
}

const okResponse = (status = 200) => ({ status, headers: { get: () => null }, body: { cancel: async () => {} } });

function form(overrides = {}) {
  return {
    enabled: '0',
    channels: [],
    emailRecipient: '',
    dateOnlyTime: '09:00',
    advanceEnabled: '0', advanceAmount: '1', advanceUnit: 'days',
    scheduledEnabled: ['0', '1'],
    overdueEnabled: ['0', '1'], overdueAmount: '1', overdueUnit: 'hours',
    repeatEnabled: '0', repeatAmount: '1', repeatUnit: 'days',
    ...overrides,
  };
}

function currentSettingsChildKeys(html) {
  return [...new Set([...html.matchAll(
    /<a\b(?=[^>]*\bdata-nav-key="(settings-[^"]+)")(?=[^>]*\baria-current="page")[^>]*>/g,
  )].map((match) => match[1]))];
}

describe('release notifications — application integration', () => {
  let tmpDir;
  let appDataRoot;
  let db;
  let backupService;
  let connection;
  let appContext;
  let runtime;
  let agent;
  let fetchCalls;
  let fetchMode;

  async function buildContext() {
    const databasePath = path.join(appDataRoot, 'creatorcrate.db');
    const authentication = installationAuthentication(appDataRoot);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    connection = issuingConnection(authentication, { database: () => appContext?.db ?? db, notifications: true });
    appContext = createApplicationContext({
      appName: 'CreatorCrate',
      appOpts: {
        appDataRoot,
        databasePath,
        migrationsDir: MIGRATIONS_DIR,
        backupService,
        hostedDatabase: backupService.hostedDatabase,
        maintenanceState: { active: false },
        authentication,
        nativeConnection: connection,
        releaseNotifications: createConfig(ENV).releaseNotifications,
      },
    }, db);
    runtime = appContext.releaseNotificationRuntime;
    agent = request.agent(appContext.handleRequest);
    await runtime.waitForIdle();
  }

  const csrf = async () => extractCsrfToken((await agent.get(BASE).expect(200)).text);
  const stored = (key, connected = appContext.db) => JSON.parse(connected.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key) ?? 'null');
  const settings = () => stored('release_notifications.settings');

  // Turned on through the application, as if an hour ago.
  async function enable(channels = ['ntfy']) {
    const token = await csrf();
    await agent.post(BASE).type('form').send({ ...form({ enabled: ['0', '1'], channels }), _csrf: token }).expect(302);
    const saved = settings();
    const earlier = new Date(Date.now() - 60 * MINUTE).toISOString();
    saved.activation.activatedAt = earlier;
    for (const channel of channels) saved.activation.channels[channel].activatedAt = earlier;
    appContext.db.prepare("UPDATE app_meta SET value = ? WHERE key = 'release_notifications.settings'").run(JSON.stringify(saved));
  }

  // A release that was planned for `minutes` ago.
  function createRelease(minutes = 2) {
    const at = new Date(Date.now() - minutes * MINUTE);
    const projectId = Number(appContext.db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url)
      VALUES ('Project', 'project-' || abs(random()), '', '', 'tbd', 'images', NULL)
    `).run().lastInsertRowid);
    const id = Number(appContext.db.prepare(`
      INSERT INTO releases (project_id, title, notes, planned_date, planned_time) VALUES (?, 'Release', '', ?, ?)
    `).run(projectId, formatLocalDate(at), formatLocalTime(at, '24h')).lastInsertRowid);
    return { id, projectId, date: formatLocalDate(at), time: formatLocalTime(at, '24h') };
  }

  const deliveries = (connected = appContext.db) => connected
    .prepare('SELECT channel, state, failure_code FROM release_notification_deliveries ORDER BY rowid').all();

  // Makes the notices that are due without claiming any.
  async function materialize() {
    const client = createNotificationClient({ connection });
    const { generation, timeZone, emailRecipient } = await client.configuration(effectiveTimeZone());
    return client.materializePage(generation, { timeZone, destinations: runtime.resolveDestinations(emailRecipient), baseUrl: null }, 0);
  }

  beforeEach(() => {
    fetchCalls = [];
    fetchMode = 'auto';
    appContext = null;
    // The real senders bind globalThis.fetch when the runtime builds them.
    vi.stubGlobal('fetch', vi.fn((url, init) => {
      const pending = deferred();
      fetchCalls.push({ url: String(url), body: JSON.parse(init.body), resolve: pending.resolve });
      if (fetchMode === 'auto') pending.resolve(okResponse());
      return pending.promise;
    }));
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-notifications-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
  });

  afterEach(async () => {
    vi.unstubAllGlobals();
    runtime?.stop();
    for (const call of fetchCalls) call.resolve(okResponse());
    await runtime?.waitForIdle();
    try { closeDatabase(appContext.db); } catch { /* already closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('mounts the Settings page with navigation, all four channels, runtime status, and timezone', async () => {
    await buildContext();
    const res = await agent.get(BASE).expect(200);

    expect(res.text).toContain('Settings — Release Notifications');
    expect(currentSettingsChildKeys(res.text)).toEqual(['settings-release-notifications']);
    expect(res.text).toMatch(/<span class="app-nav-child-label">Release Notifications<\/span>/);
    for (const channel of CHANNELS) expect(res.text).toContain(`data-release-notification-channel="${channel}"`);
    expect(res.text).toContain('https://ntfy.example.test');
    expect(res.text).toContain(effectiveTimeZone());
    expect(res.text).not.toContain(NTFY_TOKEN);

    // Existing Settings pages are unaffected.
    const other = await agent.get('/settings/open-locally').expect(200);
    expect(currentSettingsChildKeys(other.text)).toEqual(['settings-open-locally']);
  });

  it('gives no graph anything of the application\'s own notification work', async () => {
    await buildContext();
    const held = Object.entries(appContext.app.locals).filter(([name]) => /notification/i.test(name));
    expect(held).toEqual([]);
  });

  it('saves through the real app with CSRF enforced', async () => {
    await buildContext();
    await agent.post(BASE).type('form').send(form({ enabled: ['0', '1'], channels: ['ntfy'] })).expect(403);
    await agent.post(BASE).type('form').send({ ...form({ enabled: ['0', '1'], channels: ['ntfy'] }), _csrf: 'f'.repeat(64) }).expect(403);
    expect(settings()).toBeNull();

    const res = await agent.post(BASE).type('form')
      .send({ ...form({ enabled: ['0', '1'], channels: ['ntfy'] }), _csrf: await csrf() }).expect(302);
    expect(res.headers.location).toBe(`${BASE}?notice=saved`);
    expect(settings()).toMatchObject({ enabled: true, enabledChannels: ['ntfy'] });
  });

  it('routes Send Test through the runtime lane to the real sender without ledger rows', async () => {
    await buildContext();
    const token = await csrf();
    await agent.post(`${BASE}/channels/ntfy/test`).type('form').send({}).expect(403);
    expect(fetchCalls).toHaveLength(0);

    const res = await agent.post(`${BASE}/channels/ntfy/test`).type('form').send({ _csrf: token }).expect(200);

    expect(res.text).toContain('Test notification accepted by ntfy.');
    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0].url).toBe('https://ntfy.example.test/');
    expect(fetchCalls[0].body).toMatchObject({ topic: 'releases', title: 'Test notification' });
    expect(stored('release_notifications.recent_results').channels.ntfy).toMatchObject({ kind: 'test', state: 'accepted' });
    expect(deliveries()).toEqual([]);
    expect(res.text).not.toContain(NTFY_TOKEN);
  });

  it('delivers a due release on a scheduled cycle with a link built from the base URL', async () => {
    await buildContext();
    await enable();
    const { id } = createRelease();
    // Request headers never influence externally sent links.
    await agent.get(BASE).set('X-Forwarded-Host', 'evil.example.test').set('X-Forwarded-Proto', 'http').expect(200);

    await expect(runtime.runCycle()).resolves.toMatchObject({ materialized: 1, claimed: 1 });
    await runtime.waitForIdle();

    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0].body.click).toBe(`https://cc.example.test/app/releases/${id}`);
    expect(deliveries()).toEqual([{ channel: 'ntfy', state: 'accepted', failure_code: null }]);
    expect(stored('release_notifications.recent_results').channels.ntfy).toMatchObject({ kind: 'release', state: 'accepted' });
    // Once is once.
    await expect(runtime.runCycle()).resolves.toMatchObject({ materialized: 0, claimed: 0 });
  });

  it('cancels queued work with the change that makes it stale, and only then', async () => {
    await buildContext();
    await enable();
    const [published, archived, project, rescheduled, unchanged] = Array.from({ length: 5 }, () => createRelease());
    await expect(materialize()).resolves.toMatchObject({ created: 5 });
    const token = await csrf();

    await agent.post(`/releases/${published.id}/publish`).type('form').send({ _csrf: token }).expect(302);
    await agent.post(`/releases/${archived.id}/archive`).type('form').send({ _csrf: token }).expect(302);
    await agent.post(`/projects/${project.projectId}/archive`).type('form').send({ _csrf: token }).expect(302);
    const schedule = (release, expectedPlannedTime) => agent.post(`/releases/${release.id}/schedule`).set('X-CSRF-Token', token)
      .send({ plannedDate: '2099-06-20', expectedPlannedDate: release.date, expectedPlannedTime });
    await schedule(unchanged, null).expect(409);
    const res = await schedule(rescheduled, rescheduled.time).expect(200);
    expect(res.body.release.schedule).toEqual({ plannedDate: '2099-06-20', plannedTime: null });

    const rows = appContext.db.prepare(`
      SELECT o.release_id, d.state, d.failure_code FROM release_notification_deliveries d
      JOIN release_notification_occurrences o ON o.event_id = d.event_id ORDER BY o.release_id
    `).raw().all();
    expect(rows).toEqual([
      [published.id, 'cancelled', 'release_published'],
      [archived.id, 'cancelled', 'release_archived'],
      [project.id, 'cancelled', 'project_archived'],
      [rescheduled.id, 'cancelled', 'schedule_changed'],
      [unchanged.id, 'pending', null],
    ]);
  });

  it('keeps other channels, pages and changes going while one channel is slow', async () => {
    await buildContext();
    await enable(['ntfy', 'webhook']);
    createRelease();
    fetchMode = 'manual';
    await runtime.runCycle();
    await vi.waitFor(() => expect(fetchCalls).toHaveLength(2));
    const slow = fetchCalls.find(({ url }) => url.startsWith('https://ntfy'));
    const other = fetchCalls.find(({ url }) => url.startsWith('https://hooks'));
    // Nothing is held in Core for a send, so a change goes through at once.
    const { id } = createRelease();
    await agent.post(`/releases/${id}/archive`).type('form').send({ _csrf: await csrf() }).expect(302);
    await agent.get('/projects').expect(200);
    other.resolve(okResponse());
    await vi.waitFor(() => expect(deliveries()).toEqual([
      { channel: 'ntfy', state: 'sending', failure_code: null }, { channel: 'webhook', state: 'accepted', failure_code: null },
    ]));
    slow.resolve(okResponse());
    await runtime.waitForIdle();
    expect(deliveries()[0].state).toBe('accepted');
  });

  it('refuses to replace the database at once while a send is under way, and waits where it can', async () => {
    await buildContext();
    await enable();
    createRelease();
    fetchMode = 'manual';
    await runtime.runCycle();
    await vi.waitFor(() => expect(fetchCalls).toHaveLength(1));
    expect(() => appContext.beginReplacement()).toThrow('release notification work is active');
    expect(runtime.isAdmitting()).toBe(true);

    let owner = null;
    const replacing = appContext.beginReplacementAfterRebuild().then((held) => { owner = held; });
    expect(runtime.isAdmitting()).toBe(false);
    await new Promise((resolve) => { setTimeout(resolve, 50); });
    expect(owner).toBeNull();
    fetchCalls[0].resolve(okResponse());
    await replacing;
    // The send and everything after it were settled before the replacement could begin.
    expect(deliveries()).toEqual([{ channel: 'ntfy', state: 'accepted', failure_code: null }]);
    expect(stored('release_notifications.recent_results').channels.ntfy).toMatchObject({ kind: 'release' });
    owner.release();
    expect(runtime.isAdmitting()).toBe(true);
  });

  it('drains a test before a live restore, which leaves notifications disabled and settles nothing earlier', async () => {
    await buildContext();
    await enable();
    createRelease();
    await materialize();
    await backupService.createBackup(appContext.db);
    const [filename] = backupService.filenames();
    // Claimed in the database the restore replaces.
    const client = createNotificationClient({ connection });
    const before = await client.configuration(effectiveTimeZone());
    const destinations = runtime.resolveDestinations(null);
    const { claims: [claim] } = await client.claim(before.generation, { ...before, destinations }, 'ntfy');

    const token = await csrf();
    const oldDb = appContext.db;
    fetchMode = 'manual';
    const testRequest = agent.post(`${BASE}/channels/ntfy/test`).type('form').send({ _csrf: token }).then((res) => res);
    await vi.waitFor(() => expect(fetchCalls).toHaveLength(1));
    let restored = false;
    const restoreRequest = agent.post(`/settings/backups/${filename}/restore`).type('form')
      .send({ _csrf: token }).then((res) => { restored = true; return res; });
    await vi.waitFor(() => expect(runtime.isAdmitting()).toBe(false));
    await new Promise((resolve) => { setTimeout(resolve, 50); });
    expect([restored, appContext.db === oldDb, oldDb.open]).toEqual([false, true, true]);
    await expect(runtime.runCycle()).resolves.toEqual({ skipped: true, reason: 'paused' });

    fetchCalls[0].resolve(okResponse());
    expect((await testRequest).text).toContain('Test notification accepted by ntfy.');
    expect((await restoreRequest).headers.location).toBe('/settings/backups?notice=restore_success');
    await runtime.waitForIdle();

    expect(appContext.db).not.toBe(oldDb);
    expect(settings()).toMatchObject({ enabled: false, enabledChannels: ['ntfy'] });
    expect(deliveries()).toEqual([{ channel: 'ntfy', state: 'cancelled', failure_code: 'notifications_disabled' }]);
    await expect(runtime.runCycle()).resolves.toEqual({ skipped: true, reason: 'disabled' });
    expect(fetchCalls).toHaveLength(1);

    // Even with the very delivery and claim in the restored database.
    appContext.db.prepare(`UPDATE release_notification_deliveries SET state = 'sending', claim_token = ?, failure_code = NULL,
      claim_expires_at = '2999-01-01T00:00:00.000Z'`).run(claim.claim);
    for (const settling of [client.complete(before.generation, claim, { outcome: 'accepted' }), client.relinquish(before.generation, claim)]) {
      await expect(settling).rejects.toMatchObject({ name: 'NotificationRefusal', code: 'stale_generation' });
    }
    expect(deliveries()[0].state).toBe('sending');
    const { generation } = await client.configuration(effectiveTimeZone());
    expect(generation).not.toBe(before.generation);
    await expect(client.complete(generation, claim, { outcome: 'accepted' })).resolves.toMatchObject({ applied: true, state: 'accepted' });
  });

  it('resumes with notifications still enabled after a failed restore', async () => {
    await buildContext();
    await enable();
    // The worker could not install the prepared database and serves the original again.
    const generation = readCreationGeneration(db);
    backupService.installRestore = async (token) => ({ operation: 'restore_install', outcome: 'recovered', token, generation });
    await backupService.createBackup(appContext.db);
    const [filename] = backupService.filenames();
    const token = await csrf();

    const res = await agent.post(`/settings/backups/${filename}/restore`).type('form').send({ _csrf: token }).expect(302);

    expect(res.headers.location).toBe('/settings/backups?notice=restore_failed');
    expect(runtime.isAdmitting()).toBe(true);
    expect(settings()).toMatchObject({ enabled: true, enabledChannels: ['ntfy'] });
    await agent.post(`${BASE}/channels/ntfy/test`).type('form').send({ _csrf: token }).expect(200);
    expect(fetchCalls).toHaveLength(1);
  });
});
