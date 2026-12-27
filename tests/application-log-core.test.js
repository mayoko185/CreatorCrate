/**
 * The application's log over a real worker of CreatorCrate Core: what the
 * production logger and its client ask for, and what Core stores, keeps,
 * clears and refuses of it. The rules themselves are tested in Core
 * (native/creatorcrate-native/src/persistence/logs/tests.rs).
 */
import {
  afterAll, beforeAll, beforeEach, describe, expect, it, vi,
} from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { bundledWorkerPath, startNativeWorker } from '../src/native/worker-supervisor.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { createLoggingClient } from '../src/native/logging-client.js';
import { createHealthProbe } from '../src/native/health-client.js';
import { createCatalogueChanges } from '../src/native/catalogue-changes.js';
import { createCatalogueReads } from '../src/native/catalogue-client.js';
import { runWithRequestAuthority } from '../src/native/request-authority.js';
import { createApplicationLogger } from '../src/services/application-logger.js';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { openTestDatabase } from './helpers/database.js';
import { applicationLogsOf } from './helpers/application-logs.js';

const DAY_MS = 24 * 60 * 60 * 1000;

describe('the application log over CreatorCrate Core', () => {
  let directory;
  let db;
  let worker;
  let generation;
  let logs;
  let client;

  beforeAll(async () => {
    directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-application-log-core-'));
    fs.mkdirSync(path.join(directory, 'projects'));
    db = openTestDatabase(path.join(directory, 'app.db'));
    db.pragma('journal_mode = WAL');
    generation = databaseGeneration(db);
    logs = applicationLogsOf(db);
    worker = await startNativeWorker({
      executable: bundledWorkerPath(),
      production: { database: { path: path.join(directory, 'app.db'), generation }, projectsRoot: path.join(directory, 'projects') },
    });
    client = createLoggingClient({ connection: worker });
  });
  afterAll(async () => {
    await worker?.close();
    try { closeDatabase(db); } catch {}
    fs.rmSync(directory, { recursive: true, force: true });
  });
  beforeEach(() => { logs.clear(); });

  function loggerOf(options = {}) {
    const consoleSink = { error: vi.fn() };
    const logger = createApplicationLogger({ client, console: consoleSink, ...options });
    logger.bind(generation);
    return { logger, told: () => consoleSink.error.mock.calls.map(([line]) => line) };
  }
  const event = (overrides = {}) => ({
    level: 'info', kind: 'activity', subsystem: 'test', event: 'e', message: 'm', ...overrides,
  });

  it('stores an event as the logger projects it, checked and redacted again', async () => {
    const { logger } = loggerOf();
    const before = Date.now();
    expect(await logger.record(event({
      level: 'error', message: 'Rendu terminé ✓ 漢字 🎨', projectId: 4_000, correlationId: 'job-1',
      context: { watermarkId: 17, password: 'x', list: [1, 'a\u0000b', null], cut: `${'x'.repeat(1_999)}🎨` },
      error: Object.assign(new Error('at C:\\private\\x'), { code: 'EFAIL' }),
    }))).toBe(true);
    const [row] = logs.findPage();
    expect(row).toMatchObject({
      level: 'error', kind: 'activity', subsystem: 'test', event: 'e', message: 'Rendu terminé ✓ 漢字 🎨', project_id: 4_000, correlation_id: 'job-1',
    });
    expect(row.occurred_at_ms).toBeGreaterThanOrEqual(before);
    expect(JSON.parse(row.context_json)).toEqual({
      watermarkId: 17, password: '[redacted]', list: [1, 'a b', null], cut: `${'x'.repeat(1_999)}\ufffd`,
      error: { name: 'Error', message: '[redacted path]', code: 'EFAIL' },
    });
    // Core trusts none of it: the same record sent as it was.
    await client.append(generation, {
      occurredAtMs: 1, level: 'info', kind: 'activity', subsystem: 's', event: 'raw', message: 'password=p', projectId: null, correlationId: null, context: { token: 't', at: '/etc/x' },
    });
    expect(logs.findPage({ event: 'raw' })[0]).toMatchObject({ message: '[redacted secret]', context_json: '{"token":"[redacted]","at":"[redacted path]"}' });
  });

  it('refuses what is no record, another generation and what this deployment does not keep', async () => {
    const bare = {
      occurredAtMs: 1, level: 'info', kind: 'activity', subsystem: 's', event: 'e', message: 'm', projectId: null, correlationId: null, context: {},
    };
    for (const [wrong, reason] of [[{ level: 'loud' }, 'refused'], [{ kind: 'x' }, 'refused'], [{ message: '' }, 'refused'], [{ projectId: 0 }, 'refused'], [{ level: 'debug' }, 'unavailable']]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(client.append(generation, { ...bare, ...wrong })).rejects.toMatchObject({ reason });
    }
    await expect(client.append('0'.repeat(32), bare)).rejects.toMatchObject({ reason: 'stale' });
    await expect(client.prune('0'.repeat(32))).rejects.toMatchObject({ reason: 'stale' });
    expect(logs.count()).toBe(0);
    await client.append(generation, bare);
    expect(logs.count()).toBe(1);
  });

  it('keeps ninety days and fifty thousand records, whichever is less', async () => {
    const now = Date.now();
    db.prepare(`WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 52499)
      INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json)
      SELECT ? - i, 'info', 'activity', 's', CASE WHEN i < 50000 THEN 'kept' ELSE 'excess' END, 'm', '{}' FROM n`).run(now);
    logs.insert({ occurredAtMs: now - 91 * DAY_MS, event: 'old' });
    expect(await client.prune(generation)).toBe(2_501);
    expect(logs.count()).toBe(50_000);
    expect(logs.count({ event: 'kept' })).toBe(50_000);
    expect(await client.prune(generation)).toBe(0);
  });

  it('has room for a burst of a thousand events only as far as four, and loses no connection to it', async () => {
    const { logger, told } = loggerOf();
    const asked = Array.from({ length: 1_000 }, (_, index) => logger.info(event({ event: `burst.${index}` })));
    expect(asked.filter(Boolean)).toHaveLength(4);
    await logger.waitForIdle();
    expect(logs.count({ kind: 'activity' })).toBe(4);
    expect(told()).toEqual(['[CreatorCrate] Application log: 996 operations were not persisted (saturated).']);
    expect(worker.state).toBe('ready');
    expect(await logger.record(event({ event: 'after' }))).toBe(true);
  });

  it('clears everything appended before, and nothing of it follows the record that says so', async () => {
    const { logger } = loggerOf();
    const changes = createCatalogueChanges({ connection: worker });
    for (let round = 0; round < 5; round += 1) {
      logs.insert({ event: 'stored' });
      for (let index = 0; index < 4; index += 1) logger.info(event({ event: 'pending' }));
      // eslint-disable-next-line no-await-in-loop
      const deleted = await logger.clearing(() => changes.clearLogs());
      expect(deleted).toBe(round === 0 ? 5 : 6);
      // eslint-disable-next-line no-await-in-loop
      await logger.waitForIdle();
      expect(logs.findPage()).toEqual([expect.objectContaining({
        level: 'info', kind: 'activity', subsystem: 'settings', event: 'logging.cleared', message: 'Application logs cleared.', context_json: `{"deletedCount":${deleted}}`,
      })]);
    }
  });

  it('carries no authority, whatever request it runs beside', async () => {
    const authorize = vi.fn(async () => { throw new Error('asked for an authority'); });
    const { logger } = loggerOf();
    await runWithRequestAuthority(authorize, async () => {
      expect(await logger.record(event())).toBe(true);
      expect(await createHealthProbe(worker)()).toBe(true);
    });
    expect(authorize).not.toHaveBeenCalled();
    await expect(worker.jobRequest('observation_append', { authority: 1, authority_owner: '1', submission: 9_999, generation }))
      .rejects.toMatchObject({ code: 'malformed_message' });
    await expect(worker.jobRequest('health_read', { read: 'x' })).rejects.toMatchObject({ code: 'malformed_message' });
  });

  it('tells a page of the log with what is in effect', async () => {
    for (let index = 0; index < 30; index += 1) logs.insert({ occurredAtMs: index + 1, level: index % 2 ? 'warn' : 'info', event: `e${index}` });
    db.prepare("INSERT INTO app_meta (key, value) VALUES ('page_defaults.logs.level', 'warn')").run();
    try {
      const { settings } = createCatalogueReads({ connection: worker });
      const page = await settings.logs({});
      expect({ ...page, records: page.records.length }).toEqual({
        total: 15, page: 1, pages: 1, records: 15,
        options: { level: 'warn', kind: '', subsystem: '', time: '', pageSize: '50', timezone: 'local', autoRefresh: 'enabled' },
        choices: { levels: ['debug', 'error', 'fatal', 'info', 'warn'], kinds: ['activity', 'diagnostic'], subsystems: ['test'] },
      });
      expect(await settings.logs({ level: '', pageSize: '25', page: 2 })).toMatchObject({ total: 30, page: 2, pages: 2, records: { length: 5 } });
      expect(await settings.logChoices()).toEqual(page.choices);
    } finally {
      db.prepare("DELETE FROM app_meta WHERE key = 'page_defaults.logs.level'").run();
    }
  });

  it('is refused at once by a channel that is stopping', async () => {
    const channel = nativeJobChannel(worker);
    expect(channel.available()).toBe(true);
    const other = createLoggingClient({ channel: () => ({ recordObservation: async () => { throw Object.assign(new Error('gone'), { code: 'native_unavailable' }); } }) });
    await expect(other.append(generation, {})).rejects.toMatchObject({ reason: 'unavailable' });
  });
});
