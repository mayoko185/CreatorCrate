/**
 * DBF-L4-WP3: the Settings Backup client of the connected composition
 * (src/native/backup-client.js) and its protocol surface. The native worker
 * owns every Backup operation; these cases pin what the client sends, how it
 * reads every page and validity, and that each outcome reaches Settings
 * truthfully. The worker side is covered by native/creatorcrate-native/src/backup/tests.rs
 * and the connected qualification.
 */
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createApp } from '../src/app.js';
import { openDatabase, runMigrations, closeDatabase } from '../src/db.js';
import { BACKUP_TABLE_PAGE_SIZE, createNativeBackupService, NativeBackupError } from '../src/native/backup-client.js';
import { NativeJobError } from '../src/native/job-delivery.js';
import { READ_REQUESTS, RECOVERY_REQUESTS, readReadResult } from '../src/native/worker-protocol.js';
import { authorityAction, authorityTarget } from '../src/native/request-authority.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

function entry(filename, modifiedMs, sizeBytes = 4096) {
  return { filename, created_at: new Date(modifiedMs).toISOString(), modified_ms: modifiedMs, size_bytes: sizeBytes };
}

/**
 * A job channel standing in for the worker: `listing` is every managed
 * Backup newest first, `validity` each one's state, `outcome(spec)` the
 * retained summary a job ends with.
 */
function fakeChannel({ listing = [], validity = {}, outcome = () => null, admit = null, follow = null, read = null } = {}) {
  const calls = { admitted: [], specifications: [], reads: [], released: 0 };
  return {
    calls,
    reserve(projectId) {
      expect(projectId).toBe(null);
      return { release() { calls.released += 1; } };
    },
    async admit(projectId, job) {
      calls.admitted.push({ projectId, job });
      if (admit) return admit();
      return calls.admitted.length;
    },
    async follow(delivery, options) {
      expect(options.projectOperationCoordinator).toBe(null);
      expect(options.projectId).toBe(null);
      if (follow) return follow(delivery, options);
      const prepared = await options.prepare();
      const specification = JSON.parse(prepared.text);
      calls.specifications.push({ specification, paths: prepared.paths });
      delivery.authorized = true;
      return options.consume({ state: 'completed', result: { database_backup: outcome(specification) } });
    },
    async read(type, fields, { consume }) {
      calls.reads.push({ type, fields });
      if (read) return read(type, fields);
      if (type === 'backup_list') return consume(listPage(listing, fields));
      const state = validity[fields.filename] ?? 'absent';
      const listed = listing.find((e) => e.filename === fields.filename) ?? null;
      return consume({
        type: 'backup_validate',
        filename: fields.filename,
        state,
        errors: state === 'invalid' ? ['Backup failed the SQLite integrity check.'] : [],
        entry: state === 'absent' ? null : listed,
      });
    },
  };
}

// The worker's keyset page (backup.rs `list_page`) over `listing`, newest
// first: the newest older than `after`, the oldest newer than `before`, or
// the newest of all, with the counts on either side.
function listPage(listing, { limit, after = null, before = null }) {
  const key = (e) => ({ name: e.filename, modified_ms: e.modified_ms });
  const newer = (e, k) => e.modified_ms > k.modified_ms || (e.modified_ms === k.modified_ms && e.filename > k.name);
  const older = (e, k) => e.modified_ms < k.modified_ms || (e.modified_ms === k.modified_ms && e.filename < k.name);
  let entries;
  let counts;
  if (after) {
    const candidates = listing.filter((e) => older(e, after));
    entries = candidates.slice(0, limit);
    counts = { newer: listing.length - candidates.length, older: candidates.length - entries.length };
  } else if (before) {
    const candidates = listing.filter((e) => newer(e, before));
    entries = candidates.slice(Math.max(0, candidates.length - limit));
    counts = { newer: candidates.length - entries.length, older: listing.length - candidates.length };
  } else {
    entries = listing.slice(0, limit);
    counts = { newer: 0, older: listing.length - entries.length };
  }
  return {
    type: 'backup_list',
    entries,
    total: listing.length,
    ...counts,
    next: counts.older > 0 && entries.length > 0 ? key(entries.at(-1)) : null,
    previous: counts.newer > 0 && entries.length > 0 ? key(entries[0]) : null,
  };
}

// `count` Backups, newest first, a minute apart.
function inventory(count) {
  const newest = Date.parse('2026-12-19T12:00:00Z');
  return Array.from({ length: count }, (_, i) => {
    const ms = newest - i * 60_000;
    const stamp = new Date(ms).toISOString().replace(/[-:]/g, '').replace(/\.\d{3}Z$/, 'Z');
    const name = `creatorcrate-${stamp.slice(0, 4)}-${stamp.slice(4, 6)}-${stamp.slice(6, 8)}T${stamp.slice(9, 15)}Z.sqlite`;
    return entry(name, ms, 1024 * (i + 1));
  });
}

const published = (overrides = {}) => ({
  operation: 'create', outcome: 'published', stage: null, refusal: null, errors: [], failure: null,
  filename: 'creatorcrate-2026-12-19T120000Z.sqlite', size_bytes: 8192, created_at: '2026-12-19T12:00:00.000Z',
  warnings: [], progress: { copied: 2, total: 2 },
  retention: { limit: 10, counted: 1, pruned: 0, failed: 0, unlisted: false, interrupted: false },
  ...overrides,
});

describe('native Backup client', () => {
  it('creates through one phased database_backup job under the Backup grant, without project coordination', async () => {
    const channel = fakeChannel({ outcome: () => published() });
    const service = createNativeBackupService({ channel: () => channel });
    const result = await service.createBackup();
    expect(channel.calls.admitted).toEqual([{ projectId: null, job: { kind: 'database_backup', project: 'database-backup' } }]);
    expect(channel.calls.specifications).toEqual([{ specification: { operation: 'create' }, paths: 0 }]);
    expect(result).toMatchObject({ filename: 'creatorcrate-2026-12-19T120000Z.sqlite', sizeBytes: 8192, warnings: [], pruneWarnings: [] });
    expect(channel.calls.released).toBe(1);
  });

  it('reports a published Backup as created even when cleanup or retention did not complete', async () => {
    const cleanup = createNativeBackupService({ channel: () => fakeChannel({ outcome: () => published({ warnings: ['directory_sync'] }) }) });
    expect((await cleanup.createBackup()).warnings).toEqual(['directory_sync']);
    for (const retention of [{ failed: 1 }, { unlisted: true }, { interrupted: true }]) {
      const outcome = published({ retention: { ...published().retention, ...retention } });
      const service = createNativeBackupService({ channel: () => fakeChannel({ outcome: () => outcome }) });
      const result = await service.createBackup();
      expect(result.filename).toBe(outcome.filename);
      expect(result.pruneWarnings).toHaveLength(1);
    }
  });

  it('tells a creation that published nothing from one whose publication is unknown', async () => {
    const failed = createNativeBackupService({
      channel: () => fakeChannel({ outcome: () => published({ outcome: 'failed', stage: 'validation', filename: null }) }),
    });
    await expect(failed.createBackup()).rejects.toMatchObject({ name: 'NativeBackupError', disposition: 'not_performed' });
    const uncertain = createNativeBackupService({ channel: () => fakeChannel({ outcome: () => published({ outcome: 'uncertain' }) }) });
    await expect(uncertain.createBackup()).rejects.toMatchObject({ disposition: 'uncertain' });
    // Busy before admission: nothing ran.
    const busy = createNativeBackupService({
      channel: () => fakeChannel({ admit: () => { throw new NativeJobError('native_busy', 'busy'); } }),
    });
    await expect(busy.createBackup()).rejects.toMatchObject({ disposition: 'not_performed' });
    // Lost after authorization: never reported as failed.
    const lost = createNativeBackupService({
      channel: () => fakeChannel({
        follow: async (delivery) => { delivery.authorized = true; throw new NativeJobError('interrupted', 'lost'); },
      }),
    });
    await expect(lost.createBackup()).rejects.toMatchObject({ disposition: 'uncertain' });
    // Never authorized (refused at its gate, or the session ended first).
    const unauthorized = createNativeBackupService({
      channel: () => fakeChannel({ follow: async () => { throw new NativeJobError('not_executed', 'never ran'); } }),
    });
    await expect(unauthorized.createBackup()).rejects.toMatchObject({ disposition: 'not_performed' });
    // Authorized, but no retained outcome: unknown, not failed.
    const silent = createNativeBackupService({ channel: () => fakeChannel({ outcome: () => null }) });
    await expect(silent.createBackup()).rejects.toMatchObject({ disposition: 'uncertain' });
  });

  it('deletes the selected Backup by name and reports each outcome', async () => {
    const outcomes = { deleted: null, not_found: 'not_found', refused: 'refused', uncertain: 'uncertain', failed: 'not_performed' };
    for (const [outcome, disposition] of Object.entries(outcomes)) {
      const channel = fakeChannel({ outcome: (spec) => ({ operation: 'delete', outcome, filename: spec.filename }) });
      const service = createNativeBackupService({ channel: () => channel });
      const deleting = service.deleteBackup('creatorcrate-2026-01-01T000000Z.sqlite');
      if (disposition === null) {
        await expect(deleting).resolves.toEqual({ filename: 'creatorcrate-2026-01-01T000000Z.sqlite' });
      } else {
        await expect(deleting).rejects.toMatchObject({ disposition });
      }
      expect(channel.calls.specifications[0].specification).toEqual({ operation: 'delete', filename: 'creatorcrate-2026-01-01T000000Z.sqlite' });
    }
  });

  it('reads one bounded table page and validates only its Backups (L4-WP3-D04)', async () => {
    const listing = inventory(205);
    const validity = Object.fromEntries(listing.map((e, i) => [e.filename, i === 3 ? 'invalid' : 'valid']));
    validity[listing[7].filename] = 'absent';
    const channel = fakeChannel({ listing, validity });
    const service = createNativeBackupService({ channel: () => channel });
    expect(service.listBackups).toBe(undefined);

    const first = await service.listBackupPage();
    expect(channel.calls.reads.map((call) => call.type)).toEqual(['backup_list', ...Array(BACKUP_TABLE_PAGE_SIZE).fill('backup_validate')]);
    expect(channel.calls.reads[0].fields).toEqual({ limit: BACKUP_TABLE_PAGE_SIZE, after: null, before: null });
    expect(channel.calls.reads.slice(1).map((call) => call.fields.filename)).toEqual(listing.slice(0, 20).map((e) => e.filename));
    // The vanished Backup is not shown; the next page still starts after the
    // page the worker listed.
    expect(first.backups).toHaveLength(19);
    expect(first.backups.some((b) => b.filename === listing[7].filename)).toBe(false);
    expect(first.backups[3]).toEqual({ filename: listing[3].filename, createdAt: listing[3].created_at, sizeBytes: 4096, valid: false });
    expect(first).toMatchObject({ total: 205, newer: 0, older: 185, previous: null });
    expect(first.next).toEqual({ filename: listing[19].filename, modifiedMs: listing[19].modified_ms });

    // Every Backup is reachable forward, once, in order; each page request
    // makes at most one listing read and one validation per listed Backup.
    const seen = [];
    let page = first;
    let pages = 1;
    for (;;) {
      seen.push(...page.backups.map((b) => b.filename));
      if (page.next === null) break;
      channel.calls.reads.length = 0;
      page = await service.listBackupPage({ after: page.next });
      pages += 1;
      expect(channel.calls.reads.filter((call) => call.type === 'backup_list')).toHaveLength(1);
      expect(channel.calls.reads.filter((call) => call.type === 'backup_validate').length).toBeLessThanOrEqual(BACKUP_TABLE_PAGE_SIZE);
    }
    expect(pages).toBe(11);
    expect(seen).toEqual(listing.filter((e) => validity[e.filename] !== 'absent').map((e) => e.filename));
    expect(page).toMatchObject({ newer: 200, older: 0, next: null });

    // And backward from the last page.
    const back = [];
    for (;;) {
      back.unshift(...page.backups.map((b) => b.filename));
      if (page.previous === null) break;
      page = await service.listBackupPage({ before: page.previous });
    }
    expect(back).toEqual(seen);
  });

  it('aggregates the overview counts page by page, never holding the inventory (L4-WP3-D04)', async () => {
    const listing = inventory(205);
    const validity = Object.fromEntries(listing.map((e, i) => [e.filename, i === 150 ? 'invalid' : 'valid']));
    validity[listing[0].filename] = 'absent';
    const channel = fakeChannel({ listing, validity });
    const service = createNativeBackupService({ channel: () => channel });
    const summary = await service.summarizeBackups();
    expect(summary).toEqual({
      count: 204,
      invalidCount: 1,
      latest: { filename: listing[1].filename, createdAt: listing[1].created_at, sizeBytes: listing[1].size_bytes },
    });
    // One page at a time: each listing read is followed by exactly the
    // validations of its own entries before the next page is read.
    const reads = channel.calls.reads;
    const lists = reads.flatMap((call, i) => (call.type === 'backup_list' ? [i] : []));
    expect(lists).toEqual([0, 101, 202]);
    expect(reads.map((call) => call.fields.limit).filter(Boolean)).toEqual([100, 100, 100]);
    for (const [n, at] of lists.entries()) {
      const end = lists[n + 1] ?? reads.length;
      const listed = listing.slice(n * 100, n * 100 + 100).map((e) => e.filename);
      expect(reads.slice(at + 1, end).map((call) => call.fields.filename)).toEqual(listed);
    }
    // A page or validation that cannot be served rejects: no partial count.
    let validations = 0;
    const failing = createNativeBackupService({
      channel: () => fakeChannel({
        listing,
        validity,
        read: (type, fields) => {
          if (type === 'backup_validate' && (validations += 1) === 150) throw new NativeJobError('interrupted', 'retired');
          return type === 'backup_list' ? listPage(listing, fields) : { type, filename: fields.filename, state: 'valid', errors: [], entry: null };
        },
      }),
    });
    await expect(failing.summarizeBackups()).rejects.toBeInstanceOf(NativeJobError);
  });

  it('finds one selected Backup by its own validity read, listing nothing (L4-WP3-D04)', async () => {
    const listing = [entry('creatorcrate-2026-01-02T000000Z.sqlite', 2), entry('creatorcrate-2026-01-01T000000Z.sqlite', 1)];
    const channel = fakeChannel({ listing, validity: { [listing[1].filename]: 'valid' } });
    const service = createNativeBackupService({ channel: () => channel });
    expect(await service.findBackup(listing[1].filename)).toEqual({ filename: listing[1].filename, createdAt: listing[1].created_at, sizeBytes: 4096, valid: true });
    expect(channel.calls.reads).toEqual([{ type: 'backup_validate', fields: { filename: listing[1].filename } }]);
    expect(await service.findBackup('creatorcrate-2026-03-01T000000Z.sqlite')).toBe(null);
    // A name outside the managed shape is not found, without any read.
    channel.calls.reads.length = 0;
    for (const name of ['creatorcrate-manual.sqlite', '../creatorcrate.db', '']) expect(await service.findBackup(name)).toBe(null);
    expect(channel.calls.reads).toEqual([]);
    // Something a listing never presents (a symbolic link) is not found.
    const link = createNativeBackupService({
      channel: () => fakeChannel({ read: (type, fields) => ({ type, filename: fields.filename, state: 'invalid', errors: ['Backup file is a symbolic link.'], entry: null }) }),
    });
    expect(await link.findBackup(listing[0].filename)).toBe(null);
  });

  it('propagates a listing that could not be read', async () => {
    const service = createNativeBackupService({
      channel: () => fakeChannel({ read: () => { throw new NativeJobError('native_busy', 'busy'); } }),
    });
    await expect(service.listBackupPage()).rejects.toBeInstanceOf(NativeJobError);
    await expect(service.summarizeBackups()).rejects.toBeInstanceOf(NativeJobError);
  });
});

describe('native Backup protocol surface', () => {
  it('serves the Backup reads as recovery-capability reads, authorized as reads', () => {
    expect(READ_REQUESTS.get('backup_list')).toBe('backup_list');
    expect(READ_REQUESTS.get('backup_validate')).toBe('backup_validate');
    expect(RECOVERY_REQUESTS).toEqual(expect.arrayContaining(['backup_list', 'backup_validate']));
    expect(authorityAction('backup_list', { limit: 1 })).toBe('backup_list');
    expect(authorityAction('backup_validate', { filename: 'x' })).toBe('backup_validate');
    expect(authorityTarget('backup_list', { limit: 1 })).toEqual({});
  });

  it('accepts only consistent Backup read results', () => {
    const list = { type: 'backup_list', limit: 2, after: null, before: null };
    const page = listPage(inventory(5), { limit: 2 });
    expect(readReadResult(page, list).entries).toHaveLength(2);
    const middle = listPage(inventory(5), { limit: 2, after: page.next });
    expect(readReadResult(middle, { ...list, after: page.next })).toMatchObject({ newer: 2, older: 1 });
    const top = listPage(inventory(5), { limit: 2, before: middle.previous });
    expect(readReadResult(top, { ...list, before: middle.previous }).previous).toBe(null);
    const short = listPage(inventory(5), { limit: 4, before: middle.next });
    expect(readReadResult(short, { ...list, limit: 4, before: middle.next })).toMatchObject({ newer: 0, older: 2 });
    const emptied = listPage(inventory(5), { limit: 2, after: { name: 'creatorcrate-2020-01-01T000000Z.sqlite', modified_ms: 0 } });
    expect(readReadResult(emptied, list)).toMatchObject({ entries: [], newer: 5, older: 0, next: null, previous: null });
    for (const broken of [
      { ...page, next: { name: page.entries[0].filename, modified_ms: page.entries[0].modified_ms } },
      { ...page, next: null },
      { ...page, previous: { name: page.entries[0].filename, modified_ms: page.entries[0].modified_ms } },
      { ...page, total: 1 },
      { ...page, older: 2 },
      { ...page, newer: undefined },
      { ...page, entries: [...page.entries, entry('creatorcrate-2026-01-03T000000Z.sqlite', 3)] },
      { ...page, entries: [{ filename: 'x' }] },
    ]) {
      expect(() => readReadResult(broken, list)).toThrow();
    }
    // Only the side away from the cursor may leave entries out of a full page.
    const cut = middle.entries[0];
    const shortened = { ...middle, entries: [cut], older: 2, next: { name: cut.filename, modified_ms: cut.modified_ms } };
    expect(() => readReadResult(shortened, { ...list, after: page.next })).toThrow();
    // Before a cursor, a short page is the newest one: only older entries remain.
    expect(readReadResult({ ...shortened, newer: 0, older: 4, previous: null }, { ...list, before: page.next }).entries).toHaveLength(1);
    const validate = { type: 'backup_validate', filename: 'creatorcrate-2026-01-01T000000Z.sqlite' };
    const listed = entry(validate.filename, 1);
    expect(readReadResult({ ...validate, state: 'valid', errors: [], entry: listed }, validate).entry).toEqual(listed);
    expect(readReadResult({ ...validate, state: 'invalid', errors: ['Backup file is a symbolic link.'], entry: null }, validate).entry).toBe(null);
    expect(() => readReadResult({ ...validate, state: 'invalid', errors: [], entry: listed }, validate)).toThrow();
    expect(() => readReadResult({ ...validate, state: 'valid', errors: [] }, validate)).toThrow();
    expect(() => readReadResult({ ...validate, state: 'absent', errors: [], entry: listed }, validate)).toThrow();
    expect(() => readReadResult({ ...validate, state: 'valid', errors: [], entry: entry('creatorcrate-2026-01-02T000000Z.sqlite', 2) }, validate)).toThrow();
    expect(() => readReadResult({ ...validate, filename: 'creatorcrate-2026-01-02T000000Z.sqlite', state: 'valid', errors: [], entry: null }, validate)).toThrow();
  });
});

describe('Settings over the native Backup owner', () => {
  let tmpDir;
  let db;
  let channel;
  let app;
  let agent;
  let csrfToken;
  const listing = [entry('creatorcrate-2026-12-19T120000Z.sqlite', Date.parse('2026-12-19T12:00:00Z'), 10240), entry('creatorcrate-2026-12-18T120000Z.sqlite', Date.parse('2026-12-18T12:00:00Z'))];
  let outcome;

  async function build({ retention = 10, ...options } = {}) {
    channel = fakeChannel({ listing, validity: { [listing[0].filename]: 'valid', [listing[1].filename]: 'invalid' }, outcome: (spec) => outcome(spec), ...options });
    app = createApp(
      { appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects') },
      {
        backupService: createNativeBackupService({ channel: () => channel }),
        maintenanceState: { active: false },
        appDataRoot: path.join(tmpDir, 'app'),
        databasePath: path.join(tmpDir, 'app', 'creatorcrate.db'),
        migrationsDir: MIGRATIONS_DIR,
        authConfig: AUTH_CONFIG,
        backupRetentionCount: retention,
        autoScanIntervalMinutes: null,
      },
    );
    ({ agent, csrfToken } = await authenticate(app));
  }

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-backup-'));
    fs.mkdirSync(path.join(tmpDir, 'app'), { recursive: true });
    fs.mkdirSync(path.join(tmpDir, 'projects'), { recursive: true });
    db = openDatabase(path.join(tmpDir, 'app', 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    outcome = () => published();
    await build();
  });

  afterEach(() => {
    try { closeDatabase(db); } catch {}
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('shows the native listing with each validity', async () => {
    const res = await agent.get('/settings/backups').expect(200);
    expect(res.text).toContain(listing[0].filename);
    expect(res.text).toContain(listing[1].filename);
    expect(res.text.match(/status-badge--success">Valid/g)).toHaveLength(1);
    expect(res.text.match(/status-badge--error">Invalid/g)).toHaveLength(1);
    const overview = await agent.get('/settings').expect(200);
    expect(overview.text).toContain('1 invalid');
    expect(overview.text).toContain('2 / 10');
  });

  it('shows a listing that could not be read as unavailable, never as no backups', async () => {
    await build({ read: () => { throw new NativeJobError('native_busy', 'busy'); } });
    const res = await agent.get('/settings/backups').expect(200);
    expect(res.text).toContain('The backups could not be listed right now');
    expect(res.text).not.toContain('No backups yet');
    const overview = await agent.get('/settings').expect(200);
    expect(overview.text).toContain('Unavailable');
    expect(overview.text).not.toContain('None yet');
  });

  // Reads one Settings request made: [listing reads, validation reads].
  function readsOf(run) {
    const reads = channel.calls.reads.splice(0);
    return [reads.filter((r) => r.type === 'backup_list').length, reads.filter((r) => r.type === 'backup_validate').length, run];
  }

  it('pages the Backup table in bounded requests over a large zero-retention inventory (L4-WP3-D04)', async () => {
    const many = inventory(45);
    const validity = Object.fromEntries(many.map((e, i) => [e.filename, i === 30 ? 'invalid' : 'valid']));
    await build({ listing: many, validity, retention: 0 });
    channel.calls.reads.length = 0;
    const rows = (text) => [...text.matchAll(/<td><code>(creatorcrate-[^<]+)<\/code><\/td>/g)].map((m) => m[1]);
    const link = (text, rel) => text.match(new RegExp(`href="([^"]+)" rel="${rel}"`))?.[1].replaceAll('&amp;', '&') ?? null;

    const first = await agent.get('/settings/backups').expect(200);
    expect(readsOf().slice(0, 2)).toEqual([1, BACKUP_TABLE_PAGE_SIZE]);
    expect(rows(first.text)).toEqual(many.slice(0, 20).map((e) => e.filename));
    expect(first.text).toContain('Backups 1–20 of 45');
    expect(link(first.text, 'prev')).toBe(null);
    const second = await agent.get(link(first.text, 'next')).expect(200);
    expect(readsOf().slice(0, 2)).toEqual([1, BACKUP_TABLE_PAGE_SIZE]);
    expect(rows(second.text)).toEqual(many.slice(20, 40).map((e) => e.filename));
    expect(second.text).toContain('Backups 21–40 of 45');
    expect(second.text.match(/status-badge--error">Invalid/g)).toHaveLength(1);
    const third = await agent.get(link(second.text, 'next')).expect(200);
    expect(rows(third.text)).toEqual(many.slice(40).map((e) => e.filename));
    expect(third.text).toContain('Backups 41–45 of 45');
    expect(link(third.text, 'next')).toBe(null);
    const back = await agent.get(link(third.text, 'prev')).expect(200);
    expect(rows(back.text)).toEqual(many.slice(20, 40).map((e) => e.filename));
    expect(back.text).toContain('Backups 21–40 of 45');
    const top = await agent.get(link(back.text, 'prev')).expect(200);
    expect(rows(top.text)).toEqual(many.slice(0, 20).map((e) => e.filename));
    expect(top.text).toContain('Backups 1–20 of 45');
    expect(link(top.text, 'prev')).toBe(null);
    channel.calls.reads.length = 0;

    // The overview counts the whole inventory, validating it page by page.
    const overview = await agent.get('/settings').expect(200);
    const [lists, validations] = readsOf();
    expect([lists, validations]).toEqual([1, 45]);
    expect(overview.text).toMatch(/Backups retained<\/span>\s*<span class="settings-stat-value">45<\/span>/);
    expect(overview.text).toContain('1 invalid');
  });

  it('shows a page the inventory changed under truthfully, never as no backups (L4-WP3-D04)', async () => {
    channel.calls.reads.length = 0;
    const stale = await agent.get(`/settings/backups?after=creatorcrate-2020-01-01T000000Z.sqlite&after_ms=0`).expect(200);
    expect(stale.text).toContain('No backups are shown on this page');
    expect(stale.text).toContain('2 backups remain');
    expect(stale.text).toContain('href="/settings/backups">Show the newest backups');
    expect(stale.text).not.toContain('No backups yet');
    // A malformed or conflicting cursor is the newest page.
    for (const query of ['after=../app.db&after_ms=1', 'after=creatorcrate-2026-12-19T120000Z.sqlite&after_ms=x',
      `after=${listing[0].filename}&after_ms=1&before=${listing[1].filename}&before_ms=1`]) {
      const res = await agent.get(`/settings/backups?${query}`).expect(200);
      expect(res.text).toContain(listing[0].filename);
      expect(res.text).toContain('Backups 1–2 of 2');
    }
    // A validation that could not be served makes the page unavailable,
    // never an invalid Backup.
    await build({ read: (type, fields) => {
      if (type === 'backup_list') return listPage(listing, fields);
      throw new NativeJobError('interrupted', 'retired');
    } });
    const unavailable = await agent.get('/settings/backups').expect(200);
    expect(unavailable.text).toContain('The backups could not be listed right now');
    expect(unavailable.text).not.toContain('status-badge--error');
  });

  it('confirms a selected Backup by its own read, listing nothing (L4-WP3-D04)', async () => {
    channel.calls.reads.length = 0;
    await agent.get(`/settings/backups/${listing[1].filename}/delete`).expect(200);
    expect(channel.calls.reads).toEqual([{ type: 'backup_validate', fields: { filename: listing[1].filename } }]);
    await agent.get('/settings/backups/creatorcrate-manual.sqlite/delete').expect(404);
    await agent.get('/settings/backups/creatorcrate-manual.sqlite/restore').expect(404);
  });

  it('creates through the native owner and reports each outcome truthfully', async () => {
    const create = () => agent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    expect((await create()).headers.location).toBe('/settings/backups?notice=backup_created');
    expect(channel.calls.specifications.at(-1).specification).toEqual({ operation: 'create' });
    outcome = () => published({ retention: { ...published().retention, failed: 1 } });
    expect((await create()).headers.location).toBe('/settings/backups?notice=backup_created_prune_warning');
    outcome = () => published({ warnings: ['staging_cleanup'] });
    expect((await create()).headers.location).toBe('/settings/backups?notice=backup_created_cleanup_warning');
    outcome = () => published({ outcome: 'uncertain' });
    expect((await create()).headers.location).toBe('/settings/backups?notice=backup_uncertain');
    outcome = () => published({ outcome: 'failed', stage: 'snapshot' });
    expect((await create()).headers.location).toBe('/settings/backups?notice=backup_failed');
    const shown = await agent.get('/settings/backups?notice=backup_created_cleanup_warning').expect(200);
    expect(shown.text).toContain('its final cleanup did not complete');
  });

  it('refuses creation without the request CSRF token before anything is submitted', async () => {
    await agent.post('/settings/backups').type('form').send({}).expect(403);
    expect(channel.calls.admitted).toHaveLength(0);
  });

  it('confirms and deletes the selected Backup through the native owner', async () => {
    const confirm = await agent.get(`/settings/backups/${listing[1].filename}/delete`).expect(200);
    expect(confirm.text).toContain(listing[1].filename);
    await agent.get('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/delete').expect(404);
    outcome = (spec) => ({ operation: 'delete', outcome: 'deleted', filename: spec.filename });
    const deleted = await agent.post(`/settings/backups/${listing[1].filename}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
    expect(deleted.headers.location).toBe('/settings/backups?notice=backup_deleted');
    expect(channel.calls.specifications.at(-1).specification).toEqual({ operation: 'delete', filename: listing[1].filename });
    outcome = (spec) => ({ operation: 'delete', outcome: 'uncertain', filename: spec.filename });
    const uncertain = await agent.post(`/settings/backups/${listing[1].filename}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
    expect(uncertain.headers.location).toBe('/settings/backups?notice=delete_uncertain');
    outcome = (spec) => ({ operation: 'delete', outcome: 'refused', refusal: 'active_database', filename: spec.filename });
    const refused = await agent.post(`/settings/backups/${listing[1].filename}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
    expect(refused.headers.location).toBe('/settings/backups?notice=delete_failed');
  });

  it('is the only Backup service of a composition with a native connection', async () => {
    const connected = createApp(
      { appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects') },
      { maintenanceState: { active: false }, appDataRoot: path.join(tmpDir, 'app'), migrationsDir: MIGRATIONS_DIR, nativeConnection: {}, authConfig: AUTH_CONFIG },
    );
    // The listing goes to the (absent) worker, so it is unavailable: the
    // outgoing service, which would list the empty directory, is never used.
    const { agent: connectedAgent, csrfToken: connectedCsrf } = await authenticate(connected);
    const created = await connectedAgent.post('/settings/backups').type('form').send({ _csrf: connectedCsrf }).expect(302);
    expect(created.headers.location).toBe('/settings/backups?notice=backup_failed');
    const backups = path.join(tmpDir, 'app', 'backups');
    expect(fs.existsSync(backups) ? fs.readdirSync(backups) : []).toEqual([]);
    const overview = await connectedAgent.get('/settings').expect(200);
    expect(overview.text).toContain('Unavailable');
  });
});

describe('Settings Restore through the native owner', () => {
  let tmpDir;
  let db;
  let channel;
  let agent;
  let csrfToken;
  let answers;
  let seen;
  const selected = 'creatorcrate-2026-12-19T120000Z.sqlite';
  const listing = [entry(selected, Date.parse('2026-12-19T12:00:00Z'))];
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'local';
  const token = 'k'.repeat(32);

  const prepared = (overrides = {}) => ({
    operation: 'restore_prepare', outcome: 'prepared', token, generation: 'a'.repeat(32), identity: 'carried', ...overrides,
  });
  const installed = (overrides = {}) => ({
    operation: 'restore_install', outcome: 'installed', token, generation: 'b'.repeat(32), ...overrides,
  });
  const settled = (overrides = {}) => ({ operation: 'restore_settle', outcome: 'settled', token, ...overrides });
  const discarded = (spec) => ({
    operation: 'restore_discard', outcome: 'discarded', token: spec.token ?? null, reference: spec.reference ?? null,
  });
  const reference = 'f'.repeat(32);
  const observed = (overrides = {}) => ({ operation: 'restore_observe', outcome: 'observed', held: 'prepared', reference, token: null, ...overrides });

  async function build({ follow = null, open = null, replacement = null } = {}) {
    seen = { closed: [], opened: [], adopted: [], released: 0, blocked: [], invalidated: 0 };
    channel = fakeChannel({
      listing,
      validity: { [selected]: 'valid' },
      outcome: (spec) => answers[spec.operation](spec),
      follow,
    });
    const app = createApp(
      { appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects') },
      {
        backupService: createNativeBackupService({ channel: () => channel }),
        maintenanceState: { active: false },
        appDataRoot: path.join(tmpDir, 'app'),
        databasePath: path.join(tmpDir, 'app', 'creatorcrate.db'),
        migrationsDir: MIGRATIONS_DIR,
        authConfig: AUTH_CONFIG,
        autoScanIntervalMinutes: null,
        beginReplacementAfterRebuild: replacement ?? (async () => ({ release() { seen.released += 1; } })),
        onDatabaseReplaced: (attached) => { seen.adopted.push(attached); },
        blockApplication: (reason) => { seen.blocked.push(reason); },
        invalidateRestoredSessions: async () => { seen.invalidated += 1; },
        hostedDatabase: {
          close: (closed) => { seen.closed.push(closed); },
          open: open ?? ((generation) => { seen.opened.push(generation); return { generation }; }),
        },
      },
    );
    ({ agent, csrfToken } = await authenticate(app));
  }

  const restore = () => agent.post(`/settings/backups/${selected}/restore`).type('form').send({ _csrf: csrfToken });
  const operations = () => channel.calls.specifications.map(({ specification }) => specification);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-restore-'));
    fs.mkdirSync(path.join(tmpDir, 'app'), { recursive: true });
    fs.mkdirSync(path.join(tmpDir, 'projects'), { recursive: true });
    db = openDatabase(path.join(tmpDir, 'app', 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    answers = {
      restore_prepare: () => prepared(),
      restore_install: () => installed(),
      restore_settle: () => settled(),
      restore_discard: (spec) => discarded(spec),
      restore_observe: () => observed(),
    };
    await build();
  });

  afterEach(() => {
    try { closeDatabase(db); } catch {}
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('prepares under the runtime zone, installs, adopts and settles the reported generation, then revokes sessions', async () => {
    const res = await restore().expect(302);
    expect(res.headers.location).toBe('/settings/backups?notice=restore_success');
    expect(operations()).toEqual([
      { operation: 'restore_prepare', filename: selected, time_zone: zone },
      { operation: 'restore_install', token },
      { operation: 'restore_settle', token, generation: 'b'.repeat(32) },
    ]);
    expect(seen.closed).toEqual([db]);
    expect(seen.opened).toEqual(['b'.repeat(32)]);
    expect(seen.adopted).toEqual([{ generation: 'b'.repeat(32) }]);
    expect(seen).toMatchObject({ released: 1, blocked: [], invalidated: 1 });
  });

  it('reports a Restore whose material could not be removed as restored with a warning', async () => {
    answers.restore_settle = () => settled({ outcome: 'incomplete', warnings: ['material_cleanup'] });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_cleanup_warning');
    const shown = await agent.get('/settings/backups?notice=restore_cleanup_warning').expect(200);
    expect(shown.text).toContain('could not be removed afterwards');
    expect(seen.invalidated).toBe(1);
  });

  it('changes nothing live when preparation is refused, invalid or not run', async () => {
    for (const [answer, notice] of [
      [prepared({ outcome: 'refused', refusal: 'malformed_identity', token: null }), 'restore_failed'],
      [prepared({ outcome: 'invalid', token: null, errors: ['Backup failed the SQLite integrity check.'] }), 'restore_failed'],
      [prepared({ outcome: 'refused', refusal: 'busy', token: null }), 'restore_conflict'],
      [prepared({ outcome: 'refused', refusal: 'unsupported', token: null }), 'restore_unavailable'],
    ]) {
      answers.restore_prepare = () => answer;
      channel.calls.specifications.length = 0;
      expect((await restore().expect(302)).headers.location).toBe(`/settings/backups?notice=${notice}`);
      expect(operations().map((spec) => spec.operation)).toEqual(['restore_prepare']);
    }
    expect(seen).toMatchObject({ closed: [], opened: [], adopted: [], released: 0, blocked: [], invalidated: 0 });
  });

  // Delivers every job as authorized; `lose(specification)` says whether its
  // reply is lost after the worker acted on it.
  const losing = (lose) => async (delivery, options) => {
    const preparedText = await options.prepare();
    const specification = JSON.parse(preparedText.text);
    channel.calls.specifications.push({ specification, paths: preparedText.paths });
    delivery.authorized = true;
    const answer = answers[specification.operation](specification);
    if (lose(specification)) throw new NativeJobError('closed', 'reply lost');
    return options.consume({ state: 'completed', result: { database_backup: answer } });
  };

  it('discards an orphaned preparation by its observed reference and prepares again (C1-R1-F01)', async () => {
    let attempts = 0;
    answers.restore_prepare = () => {
      attempts += 1;
      return attempts === 1 ? prepared({ outcome: 'refused', refusal: 'preparation_held', token: null }) : prepared();
    };
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_success');
    expect(operations()).toEqual([
      { operation: 'restore_prepare', filename: selected, time_zone: zone },
      { operation: 'restore_observe' },
      { operation: 'restore_discard', reference },
      { operation: 'restore_prepare', filename: selected, time_zone: zone },
      { operation: 'restore_install', token },
      { operation: 'restore_settle', token, generation: 'b'.repeat(32) },
    ]);
  });

  it('discards, by its observed reference, a preparation whose reply was lost (C1-R1-F01)', async () => {
    await build({ follow: losing((spec) => spec.operation === 'restore_prepare') });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_failed');
    expect(operations()).toEqual([
      { operation: 'restore_prepare', filename: selected, time_zone: zone },
      { operation: 'restore_observe' },
      { operation: 'restore_discard', reference },
    ]);
    expect(seen).toMatchObject({ closed: [], released: 0, blocked: [] });
  });

  it('asks again for a lost discard of the same preparation, never another one (C1-R1-F01)', async () => {
    let discards = 0;
    let observations = 0;
    // Were it observed again, a later preparation would be reported.
    answers.restore_observe = () => observed({ reference: (observations += 1) === 1 ? reference : 'e'.repeat(32) });
    await build({
      follow: losing((spec) => spec.operation === 'restore_prepare' || (spec.operation === 'restore_discard' && (discards += 1) < 3)),
    });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_failed');
    expect(operations().slice(1)).toEqual([
      { operation: 'restore_observe' },
      { operation: 'restore_discard', reference },
      { operation: 'restore_discard', reference },
      { operation: 'restore_discard', reference },
    ]);
    expect(observations).toBe(1);
  });

  it('discards nothing when no reversible preparation is observed', async () => {
    for (const answer of [observed({ held: 'none', reference: null }), observed({ held: 'adopting', reference: null })]) {
      answers.restore_observe = () => answer;
      await build({ follow: losing((spec) => spec.operation === 'restore_prepare') });
      expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_failed');
      expect(operations().map((spec) => spec.operation)).toEqual(['restore_prepare', 'restore_observe']);
    }
  });

  it('discards its own preparation by its token when maintenance cannot be entered, asking again for a lost reply', async () => {
    let discards = 0;
    await build({
      replacement: async () => { throw new Error('maintenance unavailable'); },
      follow: losing((spec) => spec.operation === 'restore_discard' && (discards += 1) === 1),
    });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_conflict');
    expect(operations()).toEqual([
      { operation: 'restore_prepare', filename: selected, time_zone: zone },
      { operation: 'restore_discard', token },
      { operation: 'restore_discard', token },
    ]);
    expect(seen).toMatchObject({ closed: [], opened: [], released: 0, blocked: [] });
  });

  it('never submits a discard that names no preparation, or two', async () => {
    const service = createNativeBackupService({ channel: () => channel });
    for (const target of [undefined, {}, { token: null, reference: null }, { token, reference }]) {
      await expect(service.discardRestore(target)).rejects.toMatchObject({ disposition: 'refused' });
    }
    expect(channel.calls.admitted).toHaveLength(0);
  });

  it('discards its own preparation when the installation never began', async () => {
    await build();
    answers.restore_install = () => installed({ outcome: 'stopped', generation: null });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_failed');
    expect(operations().map((spec) => [spec.operation, spec.token ?? null])).toEqual([
      ['restore_prepare', null], ['restore_install', token], ['restore_discard', token],
    ]);
    expect(seen.opened).toEqual(['a'.repeat(32)]);
    expect(seen.invalidated).toBe(0);
  });

  it('reattaches and settles the original for the generation the worker serves; revokes sessions only after a recovery (R1-F04)', async () => {
    for (const [answer, notice, invalidated] of [
      [installed({ outcome: 'refused', refusal: 'conflict', generation: 'a'.repeat(32) }), 'restore_conflict', 0],
      [installed({ outcome: 'refused', refusal: 'frontend_open', generation: 'a'.repeat(32) }), 'restore_conflict', 0],
      [installed({ outcome: 'refused', refusal: 'workspace_ownership', generation: 'a'.repeat(32) }), 'restore_failed', 0],
      [installed({ outcome: 'recovered', generation: 'a'.repeat(32) }), 'restore_failed', 1],
    ]) {
      answers.restore_install = () => answer;
      channel.calls.specifications.length = 0;
      seen.invalidated = 0;
      expect((await restore().expect(302)).headers.location).toBe(`/settings/backups?notice=${notice}`);
      expect(operations().at(-1)).toEqual({ operation: 'restore_settle', token, generation: 'a'.repeat(32) });
      expect(seen.opened.at(-1)).toBe('a'.repeat(32));
      expect(seen.invalidated).toBe(invalidated);
    }
    expect(seen.blocked).toEqual([]);
    expect(seen.released).toBe(4);
  });

  it('accepts that a refusal before any service closed left nothing to settle', async () => {
    answers.restore_install = () => installed({ outcome: 'refused', refusal: 'conflict', generation: 'a'.repeat(32) });
    answers.restore_settle = () => settled({ outcome: 'refused', refusal: 'not_held' });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_conflict');
    expect(seen).toMatchObject({ released: 1, blocked: [], invalidated: 0 });
  });

  it('asks again for a settlement whose reply is lost, and blocks, keeping maintenance, when it is never confirmed (R1-F03)', async () => {
    let settles = 0;
    await build({
      follow: async (delivery, options) => {
        const preparedText = await options.prepare();
        const specification = JSON.parse(preparedText.text);
        channel.calls.specifications.push({ specification, paths: preparedText.paths });
        delivery.authorized = true;
        if (specification.operation === 'restore_settle' && (settles += 1) < 3) throw new NativeJobError('closed', 'reply lost');
        return options.consume({ state: 'completed', result: { database_backup: answers[specification.operation](specification) } });
      },
    });
    expect((await restore().expect(302)).headers.location).toBe('/settings/backups?notice=restore_success');
    expect(operations().filter((spec) => spec.operation === 'restore_settle')).toHaveLength(3);
    expect(seen).toMatchObject({ released: 1, invalidated: 1 });

    answers.restore_settle = () => settled({ outcome: 'refused', refusal: 'generation_mismatch' });
    await build();
    expect((await restore().expect(503)).text).toContain('could not be confirmed');
    expect(seen).toMatchObject({ released: 0, invalidated: 0 });
    expect(seen.blocked[0]).toMatch(/could not be settled/);
  });

  it('blocks the application, keeping maintenance, when the outcome cannot be confirmed', async () => {
    answers.restore_install = () => installed({ outcome: 'unavailable', generation: null });
    const unavailable = await restore().expect(503);
    expect(unavailable.text).toContain('could not be confirmed');
    expect(seen.blocked).toHaveLength(1);
    expect(seen.blocked[0]).toMatch(/^Restore /);
    expect(seen).toMatchObject({ opened: [], adopted: [], released: 0, invalidated: 0 });
    expect(operations().map((spec) => spec.operation)).toEqual(['restore_prepare', 'restore_install']);
  });

  it('blocks when the installation outcome is lost, or the database cannot be attached, settling nothing', async () => {
    await build({
      follow: async (delivery, options) => {
        const preparedText = await options.prepare();
        const specification = JSON.parse(preparedText.text);
        channel.calls.specifications.push({ specification, paths: preparedText.paths });
        delivery.authorized = true;
        if (specification.operation === 'restore_install') throw new NativeJobError('closed', 'connection lost');
        return options.consume({ state: 'completed', result: { database_backup: answers[specification.operation](specification) } });
      },
    });
    await restore().expect(503);
    expect(operations().map((spec) => spec.operation)).toEqual(['restore_prepare', 'restore_install']);
    expect(seen).toMatchObject({ opened: [], released: 0 });

    for (const outcome of ['installed', 'recovered']) {
      answers.restore_install = () => installed({ outcome });
      await build({ open: () => { throw new Error('generation mismatch'); } });
      await restore().expect(503);
      expect(operations().map((spec) => spec.operation)).toEqual(['restore_prepare', 'restore_install']);
      expect(seen).toMatchObject({ released: 0, invalidated: 0 });
      expect(seen.blocked).toHaveLength(1);
    }
  });

  it('runs one hosted Restore at a time', async () => {
    let releaseInstall;
    const installing = new Promise((resolve) => { releaseInstall = resolve; });
    answers.restore_install = () => installed();
    await build({
      follow: async (delivery, options) => {
        const preparedText = await options.prepare();
        const specification = JSON.parse(preparedText.text);
        channel.calls.specifications.push({ specification, paths: preparedText.paths });
        delivery.authorized = true;
        if (specification.operation === 'restore_install') await installing;
        return options.consume({ state: 'completed', result: { database_backup: answers[specification.operation](specification) } });
      },
    });
    const first = restore();
    const firstDone = first.then((res) => res);
    while (!operations().some((spec) => spec.operation === 'restore_install')) await new Promise((resolve) => { setTimeout(resolve, 2); });
    const second = await restore().expect(302);
    expect(second.headers.location).toBe('/settings/backups?notice=restore_conflict');
    releaseInstall();
    expect((await firstDone).headers.location).toBe('/settings/backups?notice=restore_success');
    expect(operations().filter((spec) => spec.operation === 'restore_prepare')).toHaveLength(1);
  });

  it('refuses a Restore without the request CSRF token before anything is submitted', async () => {
    await agent.post(`/settings/backups/${selected}/restore`).type('form').send({}).expect(403);
    expect(channel.calls.admitted).toHaveLength(0);
    expect(seen.closed).toEqual([]);
  });
});

describe('NativeBackupError', () => {
  it('carries what the operation established', () => {
    const error = new NativeBackupError('uncertain', 'unknown');
    expect(error).toBeInstanceOf(Error);
    expect(error.disposition).toBe('uncertain');
  });
});
