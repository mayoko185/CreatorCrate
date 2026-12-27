/**
 * The export of the application's log as it reaches a client: made by a real
 * worker of CreatorCrate Core and passed on part by part, never read twice
 * once begun. Its text, redaction and limits are tested in Core
 * (native/creatorcrate-native/src/persistence/logs/export/tests.rs), against
 * the files the application made before.
 */
import {
  afterEach, beforeEach, describe, expect, it, vi,
} from 'vitest';
import { closeDatabase } from '../src/db.js';
import { createCatalogueReads } from '../src/native/catalogue-client.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { createLogTimestampFormatter, formatLogRecord } from '../src/services/application-log-presentation.js';
import { openTestDatabase } from './helpers/database.js';
import { applicationLogsOf } from './helpers/application-logs.js';
import { catalogueReadsOf, channelOver, closeCatalogueCore, createCatalogueCore } from './helpers/catalogue-core.js';

const CHUNK = 24 * 1024;

describe('application log TXT export', () => {
  let db;
  let logs;
  beforeEach(() => {
    db = openTestDatabase();
    logs = applicationLogsOf(db);
  });
  afterEach(async () => {
    await closeCatalogueCore(db);
    closeDatabase(db);
  });

  async function exported(reads = catalogueReadsOf(db), filters = {}, options = {}) {
    const parts = [];
    const order = [];
    let head = null;
    const refused = await reads.settings.exportLogs(filters, {
      begin: async (given) => { head = given; order.push('begin'); },
      write: async (part) => { parts.push(part); order.push('write'); },
      ...options,
    });
    return { refused, head, parts, order, text: Buffer.concat(parts).toString('utf8') };
  }

  it('declares its length before it passes on whole parts in order', async () => {
    for (let index = 0; index < 400; index += 1) {
      logs.insert({ occurredAtMs: index + 1, event: `event.${index}`, message: 'Rendu terminé ✓ 漢字 🎨'.repeat(8), context: { password: 'hunter2', userEmail: 'a@b.example' } });
    }
    const { refused, head, parts, order, text } = await exported();
    expect(refused).toBe(null);
    expect(head).toEqual({ bytes: Buffer.byteLength(text), entries: 400, generatedAt: expect.stringMatching(/^\d{4}-\d\d-\d\dT[\d:.]+Z$/) });
    expect(order).toEqual(['begin', ...parts.map(() => 'write')]);
    expect(parts.length).toBeGreaterThan(5);
    expect(parts.slice(0, -1).every((part) => part.length === CHUNK)).toBe(true);
    expect(text.startsWith('CreatorCrate Logs Export\n')).toBe(true);
    expect(text).toContain(`Generated (UTC): ${head.generatedAt}\n`);
    expect(text).toContain('Review this file before sharing it.');
    expect(text.match(/^Event: event\.\d+$/gm)).toHaveLength(400);
    expect(text.indexOf('Event: event.399\n')).toBeLessThan(text.indexOf('Event: event.0\n'));
    expect(text).toContain('  password: [redacted]\n  userEmail: [redacted]\n');
    expect(text).not.toMatch(/hunter2|a@b\.example|\ufffd/);
    expect(text.endsWith('End of export.\n')).toBe(true);
  });

  it('refuses a filter that is none, and says which, before anything is passed on', async () => {
    logs.insert();
    for (const field of ['level', 'kind', 'subsystem', 'time']) {
      // eslint-disable-next-line no-await-in-loop
      const { refused, head, parts } = await exported(undefined, { [field]: 'nonsense' });
      expect([refused, head, parts]).toEqual([{ code: 'INVALID_EXPORT_FILTER', field }, null, []]);
    }
  });

  // A connection to Core whose requests a test can look at or answer itself.
  function observed(answer = () => undefined) {
    const core = createCatalogueCore(() => db);
    const requests = [];
    const reads = createCatalogueReads({
      channel: () => channelOver({
        async jobRequest(type, fields, options) {
          requests.push(type);
          const error = answer(type, fields, requests);
          if (error) throw error;
          return core.jobRequest(type, fields, options);
        },
      }),
    });
    const count = (type) => requests.filter((asked) => asked === type).length;
    return { reads, count };
  }
  const many = () => {
    for (let index = 0; index < 900; index += 1) logs.insert({ occurredAtMs: index + 1, message: 'word '.repeat(300) });
  };
  const expired = () => new WorkerErrorResponse({ code: 'read_expired', message: 'the read is no longer retained', id: null });

  it('is asked for again when its result expired before anything was passed on, and never after', async () => {
    many();
    let failing = 1;
    const early = observed((type) => (type === 'read_page' && failing-- > 0 ? expired() : undefined));
    expect((await exported(early.reads)).refused).toBe(null);
    expect(early.count('catalogue_settings')).toBe(2);

    const late = observed((type, _fields, requests) => (type === 'read_page' && requests.filter((asked) => asked === 'read_page').length === 3 ? expired() : undefined));
    const write = vi.fn(async () => {});
    const begin = vi.fn(async () => {});
    await expect(exported(late.reads, {}, { begin, write })).rejects.toMatchObject({ code: 'read_expired' });
    expect(begin).toHaveBeenCalledTimes(1);
    expect(write.mock.calls.length).toBeGreaterThan(0);
    expect([late.count('catalogue_settings'), late.count('read_release')]).toEqual([1, 1]);
  });

  it('asks for no more than its client takes, and gives the result back once that is gone', async () => {
    many();
    const { reads, count } = observed();
    const gone = new AbortController();
    let taken;
    const waiting = new Promise((resolve) => { taken = resolve; });
    const reading = exported(reads, {}, {
      signal: gone.signal,
      write: () => { taken(); return new Promise((_, reject) => { gone.signal.addEventListener('abort', () => reject(gone.signal.reason)); }); },
    });
    await waiting;
    await new Promise((resolve) => { setTimeout(resolve, 50); });
    expect(count('read_page')).toBe(1);
    gone.abort(new Error('the client left'));
    await expect(reading).rejects.toThrow('the client left');
    expect([count('read_page'), count('read_release')]).toEqual([1, 1]);
  });

  it('gives the result back when its client is gone before it is complete', async () => {
    many();
    const { reads, count } = observed();
    const begin = vi.fn();
    await expect(exported(reads, {}, { begin, signal: AbortSignal.abort(new Error('left at once')) })).rejects.toThrow('left at once');
    expect(begin).not.toHaveBeenCalled();
    expect(count('read_release')).toBe(1);
  });

  it.each([
    ['a part of another length', [[25, 30_000, 1, 'x'], [26, Buffer.alloc(100).toString('base64')]], 'a part has another length'],
    ['a part too many', [[25, 3, 1, 'x'], [26, 'YWJj'], [26, 'YWJj']], 'a part has another length'],
    ['a missing part', [[25, 30_000, 1, 'x'], [26, Buffer.alloc(CHUNK).toString('base64')]], 'it ended early'],
    ['a part before its head', [[26, 'YWJj']], 'out of place'],
    ['two heads', [[25, 3, 1, 'x'], [25, 3, 1, 'x']], 'out of place'],
    ['no head', [], 'it ended early'],
  ])('never completes with %s', async (_name, records, message) => {
    const reads = createCatalogueReads({
      channel: () => ({
        async readPaged(_type, _fields, begin) {
          const taker = begin();
          for (const record of records) taker.record(record);
          await taker.drained();
          return taker.end();
        },
      }),
    });
    const err = await exported(reads).catch((error) => error);
    expect(err).toBeInstanceOf(Error);
    expect(`${err.message} ${err.cause?.message}`).toContain(message);
  });
});

describe('the log viewer', () => {
  it('formats timestamps identically with a reused formatter', () => {
    const timestamps = [Date.UTC(2024, 0, 1, 0, 5, 9), Date.UTC(2024, 5, 1, 12, 0, 0), Date.UTC(2024, 5, 1, 23, 59, 59)];
    const cases = [
      ['UTC', '24h', ['2024-01-01 00:05:09 UTC', '2024-06-01 12:00:00 UTC', '2024-06-01 23:59:59 UTC']],
      ['UTC', '12h', ['2024-01-01 12:05:09 AM UTC', '2024-06-01 12:00:00 PM UTC', '2024-06-01 11:59:59 PM UTC']],
      ['local', '24h', ['2024-01-01 00:05:09 UTC', '2024-06-01 12:00:00 UTC', '2024-06-01 23:59:59 UTC']],
      ['America/New_York', '24h', ['2023-12-31 19:05:09 EST', '2024-06-01 08:00:00 EDT', '2024-06-01 19:59:59 EDT']],
      ['America/New_York', '12h', ['2023-12-31 7:05:09 PM EST', '2024-06-01 8:00:00 AM EDT', '2024-06-01 7:59:59 PM EDT']],
    ];
    for (const [timezone, clockFormat, expected] of cases) {
      const formatTimestamp = createLogTimestampFormatter(timezone, clockFormat);
      const rows = timestamps.map((ms) => ({ id: 1, occurred_at_ms: ms, context_json: '{}' }));
      expect(rows.map((row) => formatLogRecord(row, timezone, clockFormat).timestamp)).toEqual(expected);
      expect(rows.map((row) => formatLogRecord(row, timezone, clockFormat, formatTimestamp).timestamp)).toEqual(expected);
    }
  });
});
