import {
  afterEach, beforeEach, describe, expect, it, vi,
} from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApplicationLogger } from '../src/services/application-logger.js';
import { LoggingError, createLoggingClient } from '../src/native/logging-client.js';
import { createApplicationContext, enableAuthentication } from './helpers/app.js';
import { databaseGeneration, closeDatabase } from '../src/db.js';
import { openTestDatabase } from './helpers/database.js';
import { applicationLogsOf } from './helpers/application-logs.js';
import { processingClientDouble } from './helpers/processing-client-double.js';

const DAY_MS = 24 * 60 * 60 * 1000;

const record = (overrides = {}) => ({
  kind: 'diagnostic', subsystem: 'test', event: 'test.event', message: 'test message', ...overrides,
});
const turn = () => new Promise((resolve) => { setImmediate(resolve); });

/** A logging client whose operations end at once or, `held`, when the test says so. */
function scriptedClient({ held = false } = {}) {
  const under = [];
  const operation = () => vi.fn(() => (held ? new Promise((resolve, reject) => {
    under.push({ resolve, reject: (reason) => reject(new LoggingError(reason)) });
  }) : Promise.resolve()));
  return { append: operation(), prune: operation(), under };
}

function loggerOf(client, options = {}) {
  const consoleSink = { error: vi.fn() };
  const logger = createApplicationLogger({ client, console: consoleSink, now: () => 1_000, ...options });
  logger.bind('g1');
  return { logger, told: () => consoleSink.error.mock.calls.map(([line]) => line) };
}

const line = (count, reason) => `[CreatorCrate] Application log: ${count} operation${count === 1 ? ' was' : 's were'} not persisted (${reason}).`;
const sent = (client) => client.append.mock.calls.map(([, given]) => given);

describe('application logger', () => {
  it('validates level and kind while asking for info and above by default', async () => {
    const client = scriptedClient();
    const { logger } = loggerOf(client);

    expect(logger.debug(record())).toBe(false);
    expect(logger.info(record({ kind: 'activity' }))).toBe(true);
    expect(logger.warn(record())).toBe(true);
    await turn();
    expect(logger.error(record())).toBe(true);
    expect(logger.fatal(record())).toBe(true);
    expect(logger.log(record({ level: 'notice' }))).toBe(false);
    expect(logger.info(record({ kind: 'other' }))).toBe(false);
    for (const nothing of [null, undefined, 'text', []]) expect(logger.log(nothing)).toBe(false);
    expect(client.append).toHaveBeenCalledTimes(4);
    expect(client.append.mock.calls[0]).toEqual(['g1', {
      occurredAtMs: 1_000, level: 'info', kind: 'activity', subsystem: 'test', event: 'test.event', message: 'test message',
      projectId: null, correlationId: null, context: {},
    }]);
  });

  it('asks for debug records only when configured', () => {
    const client = scriptedClient();
    expect(loggerOf(client, { persistDebug: true }).logger.debug(record())).toBe(true);
    expect(sent(client)).toEqual([expect.objectContaining({ level: 'debug' })]);
  });

  it('redacts sensitive context and errors before they leave the process, without stacks or absolute paths', () => {
    const client = scriptedClient();
    const error = Object.assign(new Error('Failed at C:\\CreatorCrate\\secret.txt'), { code: 'EFAIL' });
    loggerOf(client).logger.error(record({
      context: {
        password: 'nope', requestBody: { unsafe: true }, nested: { path: '/srv/creatorcrate/project' }, clean: 'ok\u0000still ok', half: `${'x'.repeat(1_999)}🎨`,
      },
      error,
    }));

    const [persisted] = sent(client);
    expect(persisted.context).toEqual({
      password: '[redacted]', requestBody: '[redacted]', nested: { path: '[redacted path]' }, clean: 'ok still ok', half: `${'x'.repeat(1_999)}\ufffd`,
    });
    expect(persisted.error).toEqual({ name: 'Error', code: 'EFAIL', message: '[redacted path]' });
  });

  it('redacts delimiter-aware secrets, generic auth text and stack-shaped strings, and keeps descriptive prose', () => {
    const client = scriptedClient();
    const { logger } = loggerOf(client);
    logger.info(record({
      message: 'token=visible-token-secret',
      context: {
        noteOne: "password 'quoted-password-secret'",
        noteTwo: 'API key [bracketed-api-key-secret]',
        noteThree: 'access token (parenthesized-access-token-secret)',
        assignedValue: 'access_token=another-secret',
        quotedWindowsPath: "open 'C:\\Users\\Andy\\file.png'",
        unixPath: 'open </home/user/file.png>',
        trace: 'Error: failed\n    at run (relative.js:1:1)',
        ordinary: 'Credential validation failed',
      },
      error: new Error('Authorization: Custom visible-authorization-secret'),
    }));
    logger.error(record({ message: 'Deployment note\nat noon', error: new Error('CSRF validation failed') }));

    const [first, second] = sent(client);
    expect(first).toMatchObject({
      message: '[redacted secret]',
      context: {
        noteOne: '[redacted secret]', noteTwo: '[redacted secret]', noteThree: '[redacted secret]', assignedValue: '[redacted secret]',
        quotedWindowsPath: '[redacted path]', unixPath: '[redacted path]', trace: '[redacted stack trace]', ordinary: 'Credential validation failed',
      },
      error: { message: '[redacted secret]' },
    });
    expect(second).toMatchObject({ message: 'Deployment note at noon', error: { message: 'CSRF validation failed' } });
  });

  it('preserves only a positive safe numeric watermarkId while redacting every other Watermark value', async () => {
    const client = scriptedClient();
    const { logger } = loggerOf(client);
    logger.info(record({ context: { watermarkId: 17, watermarkPath: '/srv/watermark.png', watermarkOptions: { opacity: 0.5 }, watermark: 'payload' } }));
    expect(sent(client)[0].context).toEqual({
      watermarkId: 17, watermarkPath: '[redacted]', watermarkOptions: '[redacted]', watermark: '[redacted]',
    });
    for (const watermarkId of [0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, '17', { id: 17 }, [17]]) {
      logger.info(record({ context: { watermarkId } }));
      // eslint-disable-next-line no-await-in-loop
      await turn();
    }
    expect(sent(client)).toHaveLength(9);
    for (const { context } of sent(client).slice(1)) expect(context).toEqual({ watermarkId: '[redacted]' });
  });

  it('enforces one traversal budget and copies no more text than a context can hold', async () => {
    const client = scriptedClient();
    const { logger, told } = loggerOf(client);
    const branching = Array.from({ length: 20 }, (_, outer) => Array.from({ length: 10 }, (__, inner) => `leaf-${outer}-${inner}`));
    expect(logger.info(record({ context: { smallArray: ['first', 'second'], mixed: [branching] } }))).toBe(true);
    const [{ context }] = sent(client);
    expect(context.smallArray).toEqual(['first', 'second']);
    expect(JSON.stringify(context)).toContain('[truncated]');
    const leaves = JSON.stringify(context).match(/leaf-/g).length;
    expect(leaves > 50 && leaves <= 100).toBe(true);

    const large = Object.fromEntries(Array.from({ length: 60 }, (_, index) => [`k${index}`, 'word '.repeat(400)]));
    expect(logger.info(record({ context: large }))).toBe(false);
    expect(client.append).toHaveBeenCalledTimes(1);
    await turn();
    expect(told()).toEqual([line(1, 'oversized')]);
  });

  it('has at most four operations under way, queues none and tells a burst once', async () => {
    const client = scriptedClient({ held: true });
    const { logger, told } = loggerOf(client);
    const event = record({ level: 'info' });
    // What there is no room for is not even looked at.
    const untouched = Object.defineProperty(record({ level: 'info' }), 'context', { get() { throw new Error('copied'); } });
    const asked = Array.from({ length: 1_000 }, (_, index) => logger.log(index < 4 ? event : untouched));
    expect(asked.filter(Boolean)).toHaveLength(4);
    expect(client.append).toHaveBeenCalledTimes(4);
    expect(told()).toEqual([]);
    await turn();
    expect(told()).toEqual([line(996, 'saturated')]);

    // Nothing was kept for later: a place goes to the next event alone.
    client.under.splice(0).forEach(({ resolve }) => resolve());
    await turn();
    expect(client.append).toHaveBeenCalledTimes(4);
    expect(client.prune).toHaveBeenCalledTimes(1);
    client.under.splice(0).forEach(({ resolve }) => resolve());
    await turn();
    expect(logger.info(record())).toBe(true);
    expect(client.append).toHaveBeenCalledTimes(5);
  });

  it.each(['busy', 'unavailable', 'refused', 'stale', 'failed', 'uncertain'])('gives a place back and never rejects after an operation that ended %s', async (reason) => {
    const client = scriptedClient({ held: true });
    const { logger, told } = loggerOf(client);
    for (let round = 0; round < 3; round += 1) {
      for (let index = 0; index < 4; index += 1) expect(logger.error(record())).toBe(true);
      client.under.splice(0).forEach(({ reject }) => reject(reason));
      // eslint-disable-next-line no-await-in-loop
      await turn();
      // eslint-disable-next-line no-await-in-loop
      await turn();
    }
    // Told once; what follows is counted until it is told again.
    expect(told()).toEqual([line(4, reason)]);
    await logger.waitForIdle();
    expect(told()).toEqual([line(4, reason), line(8, reason)]);
    expect(client.prune).not.toHaveBeenCalled();
  });

  it('contains everything that throws at once: the client, the event, the clock and the console', async () => {
    const throwing = { append: vi.fn(() => { throw new Error('at C:\\private: token=secret-value'); }), prune: vi.fn() };
    const consoleSink = { error: vi.fn(() => { throw new Error('console unavailable'); }) };
    const logger = createApplicationLogger({ client: throwing, console: consoleSink });
    logger.bind('g1');

    expect(() => logger.info(record())).not.toThrow();
    expect(() => logger.log({ get level() { throw new Error('level'); } })).not.toThrow();
    expect(() => logger.log(Object.defineProperty({ ...record(), level: 'info' }, 'context', { get() { throw new Error('context'); } }))).not.toThrow();
    await turn();
    await turn();
    const lines = consoleSink.error.mock.calls.map(([told]) => told);
    // What went wrong is told by its kind alone, never in its own words.
    expect(lines).toEqual(expect.arrayContaining([line(2, 'invalid'), line(1, 'failed')]));
    expect(lines).toHaveLength(2);

    const timeless = loggerOf(scriptedClient(), { now: () => { throw new Error('clock'); } });
    expect(timeless.logger.info(record())).toBe(false);
    // Never by an event of its own.
    expect(throwing.append).toHaveBeenCalledTimes(1);
  });

  it('acknowledges an event only once it is committed', async () => {
    const client = scriptedClient({ held: true });
    const { logger } = loggerOf(client);
    const ends = [];
    const recorded = logger.record(record({ level: 'info' })).then((done) => { ends.push(done); });
    await turn();
    expect(ends).toEqual([]);
    client.under[0].resolve();
    await recorded;
    expect(ends).toEqual([true]);

    const lost = logger.record(record({ level: 'info' }));
    client.under.at(-1).reject('uncertain');
    expect(await lost).toBe(false);
    for (let index = 0; index < 4; index += 1) logger.info(record());
    expect(await logger.record(record({ level: 'info' }))).toBe(false);
    expect(await logger.record(record({ level: 'loud' }))).toBe(false);
  });

  it('attempts the retention at startup and at most once a day for one binding, failed attempts included', async () => {
    let nowMs = 1_000;
    const client = scriptedClient();
    const { logger, told } = loggerOf(client, { now: () => nowMs });

    expect(logger.prune()).toBe(true);
    expect(logger.prune()).toBe(false);
    nowMs += DAY_MS - 1;
    expect(logger.prune()).toBe(false);
    expect(logger.info(record())).toBe(true);
    await turn();
    expect(client.prune).toHaveBeenCalledTimes(1);

    // Once the day is over, the next event that is committed attempts it.
    nowMs += 1;
    client.prune.mockImplementationOnce(() => Promise.reject(new LoggingError('busy')));
    expect(logger.debug(record())).toBe(false);
    client.append.mockImplementationOnce(() => Promise.reject(new LoggingError('failed')));
    expect(logger.info(record())).toBe(true);
    await turn();
    expect(client.prune).toHaveBeenCalledTimes(1);
    for (let index = 0; index < 2; index += 1) {
      expect(logger.info(record())).toBe(true);
      // eslint-disable-next-line no-await-in-loop
      await turn();
      // eslint-disable-next-line no-await-in-loop
      await turn();
      expect(client.prune).toHaveBeenCalledTimes(2);
    }
    expect(told()).toContain(line(1, 'retention busy'));
    expect(client.prune).toHaveBeenLastCalledWith('g1');
  });

  it('never appends to a database what was observed under another', async () => {
    const client = scriptedClient({ held: true });
    const { logger, told } = loggerOf(client);
    const observed = logger.captured();
    expect(observed.info(record({ event: 'while.served' }))).toBe(true);
    logger.bind('g2');

    expect(observed.info(record({ event: 'deferred' }))).toBe(false);
    expect(await observed.record(record({ level: 'info' }))).toBe(false);
    expect(logger.info(record({ event: 'next' }))).toBe(true);
    // What was under way keeps the generation it was asked for.
    expect(client.append.mock.calls.map(([generation, { event }]) => [generation, event])).toEqual([['g1', 'while.served'], ['g2', 'next']]);
    await turn();
    expect(told()).toEqual([line(2, 'stale')]);
    // Without a database there is nothing to append to.
    logger.bind(null);
    expect(logger.info(record())).toBe(false);
    expect(logger.prune()).toBe(false);
  });

  it('keeps the binding and its day for the same database, and takes a binding back', () => {
    let nowMs = 1_000;
    const client = scriptedClient();
    const { logger } = loggerOf(client, { now: () => nowMs });
    logger.prune();
    logger.bind('g1');
    expect(logger.prune()).toBe(false);
    const back = logger.bind('g2');
    expect(logger.prune()).toBe(true);
    back();
    expect(logger.prune()).toBe(false);
    nowMs += DAY_MS;
    expect(logger.prune()).toBe(true);
    expect(client.prune.mock.calls).toEqual([['g1'], ['g2'], ['g1']]);
    // Only what is still bound is taken back.
    const late = logger.bind('g3');
    logger.bind('g4');
    late();
    logger.info(record());
    expect(client.append).toHaveBeenLastCalledWith('g4', expect.anything());
  });

  it('drops events while a database is replaced, but for what the maintenance itself records', async () => {
    const client = scriptedClient({ held: true });
    const { logger, told } = loggerOf(client);
    logger.info(record({ event: 'before' }));
    const pause = logger.pauseForMaintenance();
    let idle = false;
    const waited = pause.waitForIdle().then(() => { idle = true; });
    expect(logger.info(record({ event: 'during' }))).toBe(false);
    expect(logger.prune()).toBe(false);
    await turn();
    expect(idle).toBe(false);
    client.under[0].resolve();
    await waited;

    logger.bind('g2');
    const restored = pause.record(record({ kind: 'activity', event: 'backup.restored' }));
    client.under.at(-1).resolve();
    expect(await restored).toBe(true);
    expect(client.append).toHaveBeenLastCalledWith('g2', expect.objectContaining({ level: 'info', event: 'backup.restored' }));
    expect(client.prune).not.toHaveBeenCalled();
    pause.release();
    pause.release();
    // The new database's own day begins.
    expect(client.prune.mock.calls).toEqual([['g2']]);
    expect(await pause.record(record())).toBe(false);
    expect(logger.info(record({ event: 'after' }))).toBe(true);
    expect(sent(client).map(({ event }) => event)).toEqual(['before', 'backup.restored', 'after']);
    expect(told()).toEqual([line(1, 'maintenance')]);
  });

  it('lets nothing observed before a clearing follow it', async () => {
    const client = scriptedClient({ held: true });
    const { logger, told } = loggerOf(client);
    const order = [];
    logger.info(record({ event: 'before.one' }));
    logger.info(record({ event: 'before.two' }));
    const cleared = logger.clearing(async () => { order.push('clear'); await turn(); order.push('cleared'); return 7; });
    expect(logger.info(record({ event: 'during' }))).toBe(false);
    client.under[0].reject('failed');
    await turn();
    expect(order).toEqual([]);
    client.under[1].reject('uncertain');
    expect(await cleared).toBe(7);
    expect(order).toEqual(['clear', 'cleared']);
    // One that fails leaves the log as it is, and the logger as it was.
    await expect(logger.clearing(async () => { throw new Error('refused'); })).rejects.toThrow('refused');
    expect(logger.info(record({ event: 'after' }))).toBe(true);
    await turn();
    expect(told()).toContain(line(1, 'clearing'));
  });
});

describe('logging client', () => {
  it('sends one flat request of a record, its context once as it is', async () => {
    const calls = [];
    const client = createLoggingClient({
      channel: () => ({ recordObservation: async (...call) => { calls.push(call); return { outcome: 'committed', removed: 3 }; } }),
    });
    await client.append('g', {
      occurredAtMs: 5, level: 'info', kind: 'activity', subsystem: 's', event: 'e', message: 'm', projectId: 7, correlationId: null, context: { a: '"' },
    });
    expect(await client.prune('g')).toBe(3);
    expect(calls).toEqual([
      ['observation_append', {
        generation: 'g', occurred_at_ms: 5, level: 'info', kind: 'activity', subsystem: 's', event: 'e', message: 'm', project_id: 7, correlation_id: null, context: { a: '"' },
      }, 'observation'],
      ['observation_prune', { generation: 'g' }, 'observation'],
    ]);
  });

  it.each([
    [{ outcome: 'refused', refusal: 'stale_generation' }, 'stale'], [{ outcome: 'refused', refusal: 'other' }, 'refused'],
    [{ outcome: 'failed', failure: 'disk C:\\x' }, 'failed'], [{ outcome: 'uncertain' }, 'uncertain'], [null, 'uncertain'],
  ])('tells the end %j as "%s" and nothing of the record', async (outcome, reason) => {
    const client = createLoggingClient({ channel: () => ({ recordObservation: async () => outcome }) });
    const err = await client.append('g', { message: 'private' }).catch((error) => error);
    expect(err).toBeInstanceOf(LoggingError);
    expect([err.reason, err.message]).toEqual([reason, `The application log's operation was not completed (${reason}).`]);
  });
});

describe('application logger database lifecycle', () => {
  let directory;
  const databases = [];
  const open = (name, options) => {
    const db = openTestDatabase(path.join(directory, name), options);
    databases.push(db);
    return db;
  };
  const events = (db) => applicationLogsOf(db).findPage().map(({ event }) => event).reverse();

  beforeEach(() => { directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-application-logger-')); });
  afterEach(() => {
    for (const db of databases.splice(0)) { try { closeDatabase(db); } catch {} }
    fs.rmSync(directory, { recursive: true, force: true });
  });

  it('keeps one logger instance while binding it to the replacement database', async () => {
    const initialDb = open('initial.db');
    const replacementDb = open('replacement.db', { ownGeneration: true });
    expect(databaseGeneration(replacementDb)).not.toBe(databaseGeneration(initialDb));
    const appContext = createApplicationContext({ appName: 'CreatorCrate', appOpts: {} }, initialDb);
    const logger = appContext.app.locals.applicationLogger;
    const observed = logger.captured();
    expect(logger.info(record({ event: 'before.replace' }))).toBe(true);
    await logger.waitForIdle();

    appContext.replaceDatabase(replacementDb);
    expect(appContext.app.locals.applicationLogger).toBe(logger);
    expect(observed.info(record({ event: 'deferred' }))).toBe(false);
    expect(logger.info(record({ event: 'after.replace' }))).toBe(true);
    await logger.waitForIdle();
    expect(events(replacementDb)).toEqual(['after.replace']);
    expect(events(initialDb)).toEqual(['before.replace']);
  });

  it('keeps processing lifecycle logging on the shared logger across database replacement', async () => {
    const initialDb = open('initial.db');
    const replacementDb = open('replacement.db', { ownGeneration: true });
    const appContext = createApplicationContext({ appName: 'CreatorCrate', appOpts: {} }, initialDb);
    const client = processingClientDouble({ applicationLogger: appContext.app.locals.applicationLogger });
    const run = async (db, operation) => {
      const jobId = await client.submit({ projectId: 1, operation, assetCount: 1, plan: async () => null });
      await client.waitForIdle();
      await appContext.app.locals.applicationLogger.waitForIdle();
      expect(db.prepare('SELECT event, correlation_id FROM application_logs ORDER BY id').all()).toEqual(
        ['queued', 'started', 'succeeded'].map((state) => ({ event: `processing.job.${state}`, correlation_id: jobId })),
      );
    };
    await run(initialDb, 'convert');
    appContext.replaceDatabase(replacementDb);
    await run(replacementDb, 'archive');
  });

  it.each([false, true])('keeps one binding and one retention day through an authentication rebuild (failing: %s)', async (fails) => {
    let nowMs = 1_000;
    const client = scriptedClient();
    const applicationLogger = createApplicationLogger({ client, now: () => nowMs, console: { error() {} } });
    const db = open('auth.db');
    const appContext = createApplicationContext({ appName: 'CreatorCrate', appOpts: { applicationLogger } }, db, (graph, opts) => {
      if (fails && opts.nativeAuthEnabled) throw new Error('candidate construction failed');
      return {};
    });
    expect(client.prune).toHaveBeenCalledOnce();
    expect(await enableAuthentication(appContext)).toEqual({ outcome: fails ? 'adoption_failed' : 'committed' });
    expect(applicationLogger.info(record())).toBe(true);
    await turn();
    expect(client.append).toHaveBeenLastCalledWith(databaseGeneration(db), expect.anything());
    expect(client.prune).toHaveBeenCalledOnce();
    nowMs += DAY_MS;
    applicationLogger.info(record());
    await turn();
    expect(client.prune).toHaveBeenCalledTimes(2);
  });

  it('serves the previous database again, with its retention day, when a candidate cannot be built', async () => {
    let nowMs = 1_000;
    const client = scriptedClient();
    const applicationLogger = createApplicationLogger({ client, now: () => nowMs, console: { error() {} } });
    const initialDb = open('initial.db');
    const candidateDb = open('candidate.db', { ownGeneration: true });
    const initial = databaseGeneration(initialDb);
    const appContext = createApplicationContext({ appName: 'CreatorCrate', appOpts: { applicationLogger } }, initialDb, ({ db }) => {
      if (db === candidateDb) throw new Error('candidate app construction failed');
      return {};
    });
    expect(() => appContext.replaceDatabase(candidateDb)).toThrow('candidate app construction failed');
    expect(candidateDb.open).toBe(false);
    applicationLogger.info(record({ event: 'after.failed.replace' }));
    await turn();
    nowMs += DAY_MS;
    applicationLogger.info(record());
    await turn();
    // Nothing was ever asked of the candidate's.
    expect(client.append.mock.calls.map(([generation]) => generation)).toEqual([initial, initial]);
    expect(client.prune.mock.calls).toEqual([[initial], [initial]]);
  });
});
