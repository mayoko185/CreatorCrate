// ID-F2 — F4: every authorized unresolved operation is discoverable through a
// bounded, deterministic traversal of the recovery listing (JSON and the
// native page), without knowing its id in advance. Real application
// construction, real SQLite, the disposable ID-02 widget domain.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { decodeRecoveryCursor, encodeRecoveryCursor } from '../src/services/creation-operation-orchestrator.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken } from './helpers/auth.js';
import { addShelf, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from './helpers/creation-fixture-domain.js';
import { graphCreation, installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const PEPPER = 'a'.repeat(64);
const T0 = 1_800_000_000_000;
const SCOPE = shelfScope(1);

describe('ID-F2 F4 — bounded recovery traversal', () => {
  let tmpDir;
  let db;
  let app;
  let clock;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id-f2-pages-'));
    fs.mkdirSync(path.join(tmpDir, 'app'));
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openTestDatabase(path.join(tmpDir, 'app', 'creatorcrate.db'));
    installFixtureSchema(db);
    addShelf(db, 1);
    addShelf(db, 2);
    clock = T0;
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot: path.join(tmpDir, 'app'),
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication(PEPPER),
      creationOperationNow: () => clock,
      creationOperationAdapters: [createWidgetAdapter({ label: 'Fixture widget' })],
    });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const orchestrator = () => graphCreation(app, { database: db, installation: PEPPER, now: () => clock }).orchestrator;
  const ownerOf = async (s) => {
    const issued = (await s.agent.post('/creation-operations').set('X-CSRF-Token', s.csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: SCOPE })).body.creation;
    return { ownerKey: db.prepare('SELECT owner_key FROM creation_operations WHERE operation_id = ?').pluck().get(issued.operationId), first: issued };
  };
  const issue = (ownerKey, scope = SCOPE) => orchestrator().issue({ ownerKey, operationType: WIDGET_TYPE, scope });
  const admit = async (ownerKey, ticket, scope = SCOPE) => {
    const admitted = await orchestrator().admit({ ticket, ownerKey, operationType: WIDGET_TYPE, scope, input: { title: 'Unresolved', parts: [] } });
    expect(admitted.disposition).toBe('admitted');
  };
  const commit = async (ownerKey, ticket, title = 'Done') => {
    const delivered = await orchestrator().deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title, parts: [] } });
    expect(delivered.disposition).toBe('committed');
  };
  const listJson = (s, query = {}, scope = SCOPE) => s.agent.get('/creation-operations').query({ operationType: WIDGET_TYPE, scope, ...query });

  async function traverseJson(s, limit, between = null) {
    const pages = [];
    let cursor;
    do {
      const response = await listJson(s, { limit: String(limit), ...(cursor ? { cursor } : {}) });
      expect(response.status).toBe(200);
      expect(response.headers['cache-control']).toBe('no-store');
      const page = response.body.creation;
      expect(page.operations.length).toBeLessThanOrEqual(limit);
      pages.push(page);
      cursor = page.nextCursor;
      if (cursor) await between?.(pages.length);
    } while (cursor && pages.length < 200);
    return pages;
  }

  it('101 accepted operations of one owner/scope: every identity is reachable across bounded JSON pages, once, in order', async () => {
    const s = await authenticate(app);
    const { ownerKey, first } = await ownerOf(s);
    // All 101 share one issued_at (fixed clock): the tie-breaker alone orders them.
    const ids = [first.operationId];
    await admit(ownerKey, first.ticket);
    for (let n = 0; n < 100; n += 1) {
      const op = issue(ownerKey);
      await admit(ownerKey, op.ticket);
      ids.push(op.operationId);
    }
    expect(db.prepare("SELECT COUNT(DISTINCT issued_at) FROM creation_operations WHERE state = 'accepted'").pluck().get()).toBe(1);
    for (const limit of [50, 20, 7, 1]) {
      const pages = await traverseJson(s, limit);
      expect(pages).toHaveLength(Math.ceil(101 / limit));
      const seen = pages.flatMap((page) => page.operations.map((op) => op.operationId));
      expect(seen).toHaveLength(101);
      expect(new Set(seen).size).toBe(101);
      expect([...seen].sort()).toEqual([...ids].sort());
      expect(seen).toEqual([...ids].sort()); // equal timestamps: operation id ascending
      expect(pages.at(-1).nextCursor).toBeNull();
      pages.forEach((page) => {
        expect(page.counts).toEqual({ accepted: 101, unused: 0 });
        expect(page.operations.every((op) => op.category === 'submitted-unresolved' && op.rank === 0 && op.closable)).toBe(true);
        const serialized = JSON.stringify(page);
        expect(serialized).not.toMatch(/cc[or]1\./);
        expect(serialized).not.toContain(ownerKey);
      });
    }
    // Cursors carry only non-secret position metadata.
    const [firstPage] = await traverseJson(s, 50);
    expect(decodeRecoveryCursor(firstPage.nextCursor)).toEqual({ rank: 0, issuedAt: T0, operationId: [...ids].sort()[49] });

    // An older operation omitted from the first page is found and closed without knowing its id.
    const omitted = [...ids].sort().at(-1);
    expect(firstPage.operations.some((op) => op.operationId === omitted)).toBe(false);
    const recovered = await s.agent.post('/creation-operations/recover').set('X-CSRF-Token', s.csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: SCOPE, operationId: omitted });
    expect(recovered.body.creation).toMatchObject({ disposition: 'accepted', bound: true });
    const closed = await s.agent.post('/creation-operations/close').set('X-CSRF-Token', s.csrfToken).set('Idempotency-Key', recovered.body.creation.recoveryTicket);
    expect(closed.body.creation.disposition).toBe('closed');
    expect(db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').pluck().get(omitted)).toBe('closed');
    expect(db.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck().get()).toBe(0);
  });

  it('priority: admitted, then unused, then history; history and unused tickets never crowd admitted ones out', async () => {
    const s = await authenticate(app);
    const { ownerKey, first } = await ownerOf(s);
    const unused = [first.operationId];
    const accepted = [];
    const done = [];
    // Interleave unused, admitted and committed with mixed and equal timestamps.
    for (let n = 0; n < 30; n += 1) {
      clock = T0 + Math.floor(n / 3) * 1000;
      const kind = n % 3;
      const op = issue(ownerKey);
      if (kind === 0) unused.push(op.operationId);
      if (kind === 1) { await admit(ownerKey, op.ticket); accepted.push(op); }
      if (kind === 2) { await commit(ownerKey, op.ticket); done.push(op.operationId); }
    }
    // An expired unused ticket is history, not attention.
    clock = T0 + 9000;
    const pages = await traverseJson(s, 4);
    const seen = pages.flatMap((page) => page.operations);
    expect(seen).toHaveLength(31);
    expect(new Set(seen.map((op) => op.operationId)).size).toBe(31);
    const ranks = seen.map((op) => op.rank);
    expect(ranks).toEqual([...ranks].sort((a, b) => a - b));
    expect(seen.filter((op) => op.rank === 0).map((op) => op.operationId).sort()).toEqual(accepted.map((op) => op.operationId).sort());
    expect(seen.filter((op) => op.rank === 1).map((op) => op.operationId).sort()).toEqual(unused.sort());
    expect(seen.filter((op) => op.rank === 2).map((op) => op.operationId).sort()).toEqual(done.sort());
    // Within a rank: newest first, then operation id.
    for (const rank of [0, 1, 2]) {
      const inRank = seen.filter((op) => op.rank === rank);
      const sorted = [...inRank].sort((a, b) => (b.issuedAt - a.issuedAt) || (a.operationId < b.operationId ? -1 : 1));
      expect(inRank.map((op) => op.operationId)).toEqual(sorted.map((op) => op.operationId));
    }
    expect(pages[0].counts).toEqual({ accepted: 10, unused: 11 });
    // After expiry, the unused tickets become history (expired-unused).
    clock = db.prepare('SELECT MAX(admission_deadline) FROM creation_operations').pluck().get() + 1;
    const later = (await traverseJson(s, 50)).flatMap((page) => page.operations);
    expect(later.filter((op) => op.rank === 1)).toEqual([]);
    expect(later.find((op) => op.operationId === first.operationId)).toMatchObject({ rank: 2, category: 'expired-unused' });
  });

  it('additions and resolutions between page reads: no pre-existing unchanged row is skipped or duplicated', async () => {
    const s = await authenticate(app);
    const { ownerKey, first } = await ownerOf(s);
    await admit(ownerKey, first.ticket);
    const tickets = new Map([[first.operationId, first.ticket]]);
    for (let n = 0; n < 24; n += 1) {
      clock = T0 + n; // distinct timestamps, newest first
      const op = issue(ownerKey);
      await admit(ownerKey, op.ticket);
      tickets.set(op.operationId, op.ticket);
    }
    const all = [...tickets.keys()];
    let resolved = null;
    let inserted = null;
    const pages = await traverseJson(s, 5, async (pageNumber) => {
      if (pageNumber === 1) {
        // A new operation is issued and admitted after the traversal began.
        clock = T0 + 1000;
        inserted = issue(ownerKey);
        await admit(ownerKey, inserted.ticket);
      }
      if (pageNumber === 2) {
        // An operation not yet visited resolves (moves to history).
        resolved = first.operationId;
        await commit(ownerKey, tickets.get(resolved), 'Unresolved');
      }
    });
    const seen = pages.flatMap((page) => page.operations.map((op) => op.operationId));
    // Every pre-existing operation is seen; the one that resolved is seen in its new rank.
    for (const id of all) expect(seen).toContain(id);
    expect(pages.flatMap((page) => page.operations).find((op) => op.operationId === resolved)).toMatchObject({ rank: 2, category: 'committed' });
    expect(seen.filter((id) => all.includes(id) && id !== resolved).length).toBe(all.length - 1);
    expect(new Set(seen).size).toBe(seen.length);
    // The newly inserted one sorts before the cursor; a fresh first page shows it.
    expect(seen).not.toContain(inserted.operationId);
    const fresh = (await listJson(s, { limit: '5' })).body.creation;
    expect(fresh.operations[0].operationId).toBe(inserted.operationId);
  });

  it('owner, type and scope boundaries hold for every page and for any cursor', async () => {
    const s = await authenticate(app);
    const { ownerKey, first } = await ownerOf(s);
    await admit(ownerKey, first.ticket);
    const otherOwner = orchestrator().resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'someone-else' } });
    const foreign = [];
    for (let n = 0; n < 12; n += 1) {
      const op = issue(otherOwner);
      await admit(otherOwner, op.ticket);
      foreign.push(op.operationId);
    }
    const otherScope = [];
    for (let n = 0; n < 6; n += 1) {
      const op = issue(ownerKey, shelfScope(2));
      await admit(ownerKey, op.ticket, shelfScope(2));
      otherScope.push(op.operationId);
    }
    const mine = (await traverseJson(s, 3)).flatMap((page) => page.operations.map((op) => op.operationId));
    expect(mine).toEqual([first.operationId]);
    const scope2 = (await listJson(s, { limit: '50' }, shelfScope(2))).body.creation;
    expect(scope2.operations.map((op) => op.operationId).sort()).toEqual(otherScope.sort());
    expect(scope2.counts).toEqual({ accepted: 6, unused: 0 });
    // A cursor positioned on another owner's row only positions this owner's traversal.
    const forgedCursor = encodeRecoveryCursor({ rank: 0, issuedAt: T0, operationId: [...foreign].sort()[0] });
    const forged = (await listJson(s, { limit: '50', cursor: forgedCursor })).body.creation;
    expect(forged.operations.every((op) => !foreign.includes(op.operationId))).toBe(true);
    expect(JSON.stringify(forged)).not.toContain(otherOwner);
    // The other owner sees only its own (12), never this owner's.
    const theirs = await orchestrator().list({ ownerKey: otherOwner, operationType: WIDGET_TYPE, scope: SCOPE, limit: 50 });
    expect(theirs.operations.map((op) => op.operationId).sort()).toEqual(foreign.sort());
    expect(theirs.counts).toEqual({ accepted: 12, unused: 0 });
  });

  it('pagination inputs are validated (JSON and native page) and response bounds are kept', async () => {
    const s = await authenticate(app);
    await ownerOf(s);
    for (const cursor of ['x', 'c1.', 'c1.!!', 'c2.WzAsMSwiYSJd', encodeRecoveryCursor({ rank: 3, issuedAt: 1, operationId: 'a'.repeat(32) }),
      `c1.${Buffer.from(JSON.stringify([0, -1, 'a'.repeat(32)])).toString('base64url')}`,
      `c1.${Buffer.from(JSON.stringify([0, 1, 'NOT-AN-ID'])).toString('base64url')}`,
      `c1.${'A'.repeat(200)}`]) {
      const json = await listJson(s, { cursor });
      expect(json.status).toBe(400);
      expect(json.body.code).toBe('CREATION_CURSOR_INVALID');
      const page = await s.agent.get('/creation-operations/recovery').query({ operationType: WIDGET_TYPE, scope: SCOPE, cursor });
      expect(page.status).toBe(400);
    }
    const repeated = await s.agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${SCOPE}&cursor=a&cursor=b`);
    expect(repeated.status).toBe(400);
    for (const limit of ['0', '51', 'abc', '-1', '1.5']) {
      expect((await listJson(s, { limit })).status).toBe(400);
    }
    expect((await listJson(s, { limit: '50' })).status).toBe(200);
    expect((await orchestrator().list({ ownerKey: 'b'.repeat(64), operationType: WIDGET_TYPE, scope: SCOPE, limit: 5, cursor: 'bogus' })).disposition).toBe('invalid-cursor');
  });

  it('native page: bounded pages with Next/First links reach every operation; an omitted older one is closed natively', async () => {
    const s = await authenticate(app);
    const { ownerKey, first } = await ownerOf(s);
    await admit(ownerKey, first.ticket);
    const ids = [first.operationId];
    for (let n = 0; n < 100; n += 1) {
      const op = issue(ownerKey);
      await admit(ownerKey, op.ticket);
      ids.push(op.operationId);
    }
    let location = `/creation-operations/recovery?operationType=${encodeURIComponent(WIDGET_TYPE)}&scope=${encodeURIComponent(SCOPE)}`;
    const seen = [];
    const pageLocations = [];
    for (let guard = 0; guard < 20 && location; guard += 1) {
      const page = await s.agent.get(location);
      expect(page.status).toBe(200);
      expect(page.text).not.toMatch(/cc[or]1\./);
      expect(page.text).toContain('101 submissions need attention.');
      const rows = [...page.text.matchAll(/data-creation-recovery-operation="([0-9a-f]{32})"/g)].map((m) => m[1]);
      expect(rows.length).toBeLessThanOrEqual(20);
      seen.push(...rows);
      pageLocations.push(location);
      if (guard > 0) expect(page.text).toContain('data-creation-recovery-first');
      const next = page.text.match(/href="([^"]+)" rel="next" data-creation-recovery-next/);
      location = next ? next[1].replaceAll('&amp;', '&') : null;
    }
    expect(pageLocations).toHaveLength(6);
    expect(seen).toHaveLength(101);
    expect(new Set(seen).size).toBe(101);
    expect([...seen].sort()).toEqual([...ids].sort());
    // Close an operation found only on the last page; the redirect keeps the page.
    const lastPage = await s.agent.get(pageLocations.at(-1));
    const target = [...lastPage.text.matchAll(/data-creation-recovery-operation="([0-9a-f]{32})"/g)].at(-1)[1];
    const cursor = new URL(pageLocations.at(-1), 'http://x').searchParams.get('cursor');
    expect(lastPage.text).toContain(`<input type="hidden" name="cursor" value="${cursor}">`);
    const closed = await s.agent.post('/creation-operations/recovery/close').type('form')
      .send({ _csrf: extractCsrfToken(lastPage.text), operationType: WIDGET_TYPE, scope: SCOPE, operationId: target, cursor });
    expect(closed.status).toBe(303);
    expect(closed.headers.location).toContain(`cursor=${encodeURIComponent(cursor)}`);
    expect(closed.headers.location).toContain(`outcome=closed&operation=${target}`);
    expect(db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').pluck().get(target)).toBe('closed');
    const after = await s.agent.get(closed.headers.location);
    expect(after.text).toContain('The submission was cancelled.');
    expect(after.text).toContain('100 submissions need attention.');
    // A malformed cursor in the Close form is refused before anything runs.
    const bad = await s.agent.post('/creation-operations/recovery/close').type('form')
      .send({ _csrf: extractCsrfToken(lastPage.text), operationType: WIDGET_TYPE, scope: SCOPE, operationId: ids[0], cursor: 'bogus' });
    expect(bad.status).toBe(400);
    expect(db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').pluck().get(ids[0])).toBe('accepted');
  });
});
