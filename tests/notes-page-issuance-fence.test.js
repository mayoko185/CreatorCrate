// WP04A-F3 — authoritative scoped New Page issuance in both modes.
//
// Every ordinary notes.page.create issuance (the enhanced shared POST
// /creation-operations, and the native preparation POST /notes/new/prepare)
// is asked of Core as exclusive (the adapter's `issuance: 'exclusive'`):
// refused with the typed 409 CREATION_UNRESOLVED while this owner has, for the
// same Book or Chapter, an issued-and-deliverable or accepted-and-unresolved
// operation. Cached client discovery is never clearance. Real disposable
// SQLite databases, the production application and Notes adapters. Core's own
// check-and-insert transaction is tested with it (persistence/issuance/tests.rs).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { openDatabase, closeDatabase } from '../src/db.js';
import { createApp, shelfOf } from './helpers/app.js';
import {
  NOTE_PAGE_CREATE_OPERATION as PAGE,
  PROJECT_NOTE_CREATE_OPERATION as PROJECT_NOTE,
} from '../src/services/note-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';
import { graphCreation, installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';
import { ageCreationOperations } from './helpers/native-creation-ledger-double.js';

const PEPPER = '6'.repeat(64);
const DAY = 24 * 60 * 60 * 1000;
// Longer than any test takes.
const MARGIN = 10 * 60 * 1000;
const EVIDENCE_DIR = process.env.NOTES_WP04AF3_EVIDENCE_DIR || null;

function recordEvidence(name, data) {
  if (!EVIDENCE_DIR) return;
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  fs.writeFileSync(path.join(EVIDENCE_DIR, `${name}.json`), `${JSON.stringify(data, null, 2)}\n`);
}

const ticketOf = (html) => html.match(/name="_creationOperation" value="([^"]+)" data-native-creation-ticket="([a-z]+)"/);
const associationOf = (html) => html.match(/data-native-creation-operation="([0-9a-f]{32})" data-native-creation-mode="([a-z]+)"/);

describe('WP04A-F3 authoritative New Page issuance (native and enhanced)', () => {
  let tmpDir;
  let databasePath;
  let db;
  let app;
  let agent;
  let csrf;
  let book;
  let chapter;
  let projectId;

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opsFor = (scope) => db.prepare('SELECT operation_id, owner_key, state, payload_fingerprint FROM creation_operations WHERE target_scope = ? ORDER BY issued_at, operation_id').all(scope);
  const graph = () => ({
    notes: db.prepare('SELECT id, book_id, chapter_id, title, hex(content) AS hex FROM notes ORDER BY id').all(),
    receipts: db.prepare('SELECT operation_id, target_scope, state FROM creation_operations ORDER BY issued_at, operation_id').all(),
    identities: db.prepare('SELECT note_id, operation_id FROM note_creation_operations ORDER BY note_id').all(),
  });
  const enhancedIssue = (scope, { as = agent, token = csrf } = {}) => as.post('/creation-operations')
    .set('X-CSRF-Token', token).set('Accept', 'application/json').send({ operationType: PAGE, scope });
  const parentOf = (scope) => (scope.startsWith('chapter:') ? { chapterId: scope.slice(8) } : { bookId: scope.slice(5) });
  async function prepare(scope, values = {}) {
    const response = await agent.post('/notes/new/prepare').type('form')
      .send({ _csrf: csrf, ...parentOf(scope), title: '', content: '', ...values }).expect(200);
    return { html: response.text, ticket: ticketOf(response.text)?.[1] ?? null, mode: ticketOf(response.text)?.[2] ?? null };
  }
  const deliverJson = (ticket, scope, body) => agent.post('/notes').set('Accept', 'application/json')
    .set('Idempotency-Key', ticket).type('form').send({ _csrf: csrf, ...parentOf(scope), ...body });
  const close = (ticket) => agent.post('/creation-operations/close').set('X-CSRF-Token', csrf).set('Idempotency-Key', ticket).send({});
  const injectFailure = () => db.exec("CREATE TRIGGER wp04af3_rollback BEFORE INSERT ON note_creation_operations BEGIN SELECT RAISE(ABORT, 'WP04A-F3 injected failure'); END");
  const removeFailure = () => db.exec('DROP TRIGGER wp04af3_rollback');

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04af3-issue-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    app = createApp({
      appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, { appDataRoot, authentication: installationAuthentication(PEPPER), authConfig: AUTH_CONFIG, creationOperationNow: () => Date.now() });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    book = shelfOf(app).createBook({ title: 'Fence Book' });
    chapter = shelfOf(app).createChapter({ bookId: book.id, title: 'Fence Chapter' });
    projectId = Number(db.prepare(
      `INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
       VALUES ('Fence Project', 'fence-project', '', '', 'tbd', NULL, 'images')`,
    ).run().lastInsertRowid);
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe.each([['Book', () => `book:${book.id}`], ['Chapter', () => `chapter:${chapter.id}`]])('%s scope', (kind, scopeOf) => {
    it('A — a native preparation fences enhanced ordinary issuance (cached discovery is not clearance); releasing K1 creates exactly one Page', async () => {
      const scope = scopeOf();
      // The enhanced form's discovery ran before K1 existed: empty listing.
      const listed = await agent.get('/creation-operations').query({ operationType: PAGE, scope }).expect(200);
      expect(listed.body.creation.counts).toEqual({ accepted: 0, unused: 0 });
      const k1 = await prepare(scope, { title: 'Original A', content: 'Identical source and intent' });
      expect(k1.mode).toBe('fresh');
      // Enhanced Create with that cached clearance: refused, typed, nothing issued.
      const refused = await enhancedIssue(scope).expect(409);
      expect(refused.headers['cache-control']).toBe('no-store');
      expect(refused.body).toEqual({
        status: 'error', code: 'CREATION_UNRESOLVED',
        message: 'An earlier submission here is not resolved yet, so nothing new was started.',
        creation: { disposition: 'unresolved', operationType: PAGE, scope, counts: { accepted: 0, unused: 1 } },
      });
      expect(opsFor(scope)).toHaveLength(1);
      // Release K1 (native): exactly one Page, one receipt, one identity.
      await agent.post('/notes').type('form').send({ _csrf: csrf, _creationOperation: k1.ticket, ...parentOf(scope), title: 'Original A', content: 'Identical source and intent' }).expect(303);
      const after = graph();
      expect(after.notes).toHaveLength(1);
      expect(after.receipts).toEqual([{ operation_id: opsFor(scope)[0].operation_id, target_scope: scope, state: 'committed' }]);
      expect(after.identities).toEqual([{ note_id: after.notes[0].id, operation_id: after.receipts[0].operation_id }]);
      expect(count('note_revisions')).toBe(0);
      recordEvidence(`A-native-fences-enhanced-${kind.toLowerCase()}`, after);
    });

    it('B — enhanced ordinary issuance fences a native preparation; the draft is kept and nothing is issued', async () => {
      const scope = scopeOf();
      const k = (await enhancedIssue(scope).expect(201)).body.creation;
      const native = await prepare(scope, { title: 'Kept draft', content: 'keep me' });
      expect(native.ticket).toBeNull();
      expect(native.html).toContain('An earlier New Page submission here is not resolved yet');
      expect(native.html).toContain('>keep me</textarea>');
      expect(opsFor(scope).map((row) => row.operation_id)).toEqual([k.operationId]);
    });
  });

  it('E — an issued deliverable operation fences until its deadline; G — an expired unused one permits intentional fresh issuance', async () => {
    const scope = `book:${book.id}`;
    await enhancedIssue(scope).expect(201);
    ageCreationOperations(db, 7 * DAY - MARGIN);
    expect((await enhancedIssue(scope).expect(409)).body.code).toBe('CREATION_UNRESOLVED');
    expect((await prepare(scope)).ticket).toBeNull();
    ageCreationOperations(db, MARGIN);
    expect((await enhancedIssue(scope).expect(201)).body.creation.disposition).toBe('issued');
  });

  it('F — an accepted operation fences, including after its original admission deadline; L — its original retry stays valid', async () => {
    const scope = `chapter:${chapter.id}`;
    const k1 = (await enhancedIssue(scope).expect(201)).body.creation;
    injectFailure();
    try {
      await deliverJson(k1.ticket, scope, { title: 'Accepted A', content: 'a' }).expect(500);
    } finally {
      removeFailure();
    }
    expect(opsFor(scope)[0].state).toBe('accepted');
    expect((await enhancedIssue(scope).expect(409)).body.creation.counts).toEqual({ accepted: 1, unused: 0 });
    ageCreationOperations(db, 30 * DAY);
    expect((await enhancedIssue(scope).expect(409)).body.creation.counts).toEqual({ accepted: 1, unused: 0 });
    expect((await prepare(scope)).ticket).toBeNull();
    // The original's exact retry is not issuance and is not fenced.
    const retried = await deliverJson(k1.ticket, scope, { title: 'Accepted A', content: 'a' }).expect(201);
    expect(count('notes')).toBe(1);
    expect(graph().identities).toEqual([{ note_id: retried.body.page.id, operation_id: k1.operationId }]);
    expect((await enhancedIssue(scope).expect(201)).body.creation.disposition).toBe('issued');
  });

  it('H — a confirmed Close permits intentional fresh issuance', async () => {
    const scope = `book:${book.id}`;
    const k1 = (await enhancedIssue(scope).expect(201)).body.creation;
    await enhancedIssue(scope).expect(409);
    expect((await close(k1.ticket).expect(200)).body.creation.disposition).toBe('closed');
    const fresh = (await enhancedIssue(scope).expect(201)).body.creation;
    expect(fresh.operationId).not.toBe(k1.operationId);
    expect(count('notes')).toBe(0);
  });

  it('I — another parent, another owner and the Project Note type are not blocked (N: Project Note keeps open issuance)', async () => {
    await enhancedIssue(`book:${book.id}`).expect(201);
    expect((await enhancedIssue(`chapter:${chapter.id}`).expect(201)).body.creation.disposition).toBe('issued');
    const other = shelfOf(app).createBook({ title: 'Other Book' });
    await enhancedIssue(`book:${other.id}`).expect(201);
    const { orchestrator } = graphCreation(app, { database: db, installation: PEPPER, now: () => Date.now() });
    const otherAuth = { enabled: true, authenticated: true, username: 'someone-else' };
    const ownerB = orchestrator.resolveOwnerKey({ auth: otherAuth });
    expect(orchestrator.issue({ ownerKey: ownerB, operationType: PAGE, scope: `book:${book.id}`, context: { auth: otherAuth } }).disposition).toBe('issued');
    expect(orchestrator.issue({ ownerKey: ownerB, operationType: PAGE, scope: `book:${book.id}`, context: { auth: otherAuth } }).disposition).toBe('unresolved');
    // Project Note: two unresolved operations for one Project, both issued.
    const issueProject = () => agent.post('/creation-operations').set('X-CSRF-Token', csrf).set('Accept', 'application/json')
      .send({ operationType: PROJECT_NOTE, scope: `project:${projectId}` }).expect(201);
    const p1 = (await issueProject()).body.creation.operationId;
    const p2 = (await issueProject()).body.creation.operationId;
    expect(p1).not.toBe(p2);
  });

  it('J — writer contention withholds issuance (503 CREATION_BUSY, nothing written)', async () => {
    const other = openDatabase(databasePath);
    other.pragma('busy_timeout = 0');
    const previous = db.pragma('busy_timeout', { simple: true });
    db.pragma('busy_timeout = 0');
    other.exec('BEGIN IMMEDIATE');
    try {
      const busy = await enhancedIssue(`book:${book.id}`);
      expect(busy.status).toBe(503);
      expect(busy.body).toMatchObject({ code: 'CREATION_BUSY', creation: { disposition: 'contention' } });
      expect(busy.body.creation.ticket).toBeUndefined();
    } finally {
      other.exec('ROLLBACK');
      closeDatabase(other);
      db.pragma(`busy_timeout = ${previous}`);
    }
    expect(count('creation_operations')).toBe(0);
  });

  it('M — verification-only bound recovery completes the original under ccr1 while new issuance stays fenced', async () => {
    const scope = `book:${book.id}`;
    const k1 = (await enhancedIssue(scope).expect(201)).body.creation;
    injectFailure();
    try {
      await deliverJson(k1.ticket, scope, { title: 'Bound', content: 'bound body' }).expect(500);
    } finally {
      removeFailure();
    }
    const recovered = await agent.post('/creation-operations/recover').set('X-CSRF-Token', csrf).set('Accept', 'application/json')
      .send({ operationType: PAGE, scope, operationId: k1.operationId }).expect(200);
    const recoveryTicket = recovered.body.creation.recoveryTicket;
    expect(recoveryTicket).toMatch(/^ccr1\./);
    await enhancedIssue(scope).expect(409);
    // A changed draft under the verification ticket is refused, nothing written.
    expect((await deliverJson(recoveryTicket, scope, { title: 'Bound', content: 'other' })).status).toBe(409);
    const done = await deliverJson(recoveryTicket, scope, { title: 'Bound', content: 'bound body' }).expect(201);
    expect(graph().identities).toEqual([{ note_id: done.body.page.id, operation_id: k1.operationId }]);
    expect(count('notes')).toBe(1);
  });

  it('native forms render a non-secret operation association beside their ticket (fresh, retained, verify, resume without ticket)', async () => {
    const scope = `book:${book.id}`;
    const fresh = await prepare(scope, { title: 'A' });
    const freshId = opsFor(scope)[0].operation_id;
    expect(associationOf(fresh.html)?.slice(1)).toEqual([freshId, 'fresh']);
    expect(fresh.html).not.toMatch(/data-native-creation-operation="[^"]*\./);
    // Retained after a rolled-back accepted delivery.
    injectFailure();
    let retained;
    try {
      retained = await agent.post('/notes').type('form').send({ _csrf: csrf, _creationOperation: fresh.ticket, bookId: String(book.id), title: 'A', content: '' }).expect(500);
    } finally {
      removeFailure();
    }
    expect(associationOf(retained.text)?.slice(1)).toEqual([freshId, 'retained']);
    // Verification-only resume.
    const resumed = await agent.get('/notes/new').query({ bookId: book.id, resumeOperation: freshId }).expect(200);
    expect(associationOf(resumed.text)?.slice(1)).toEqual([freshId, 'verify']);
    expect(ticketOf(resumed.text)[1]).toMatch(/^ccr1\./);
    // Committed: a resume issues no ticket but still names the operation.
    await agent.post('/notes').type('form').send({ _csrf: csrf, _creationOperation: fresh.ticket, bookId: String(book.id), title: 'A', content: '' }).expect(303);
    const committed = await agent.get('/notes/new').query({ bookId: book.id, resumeOperation: freshId }).expect(200);
    expect(ticketOf(committed.text)).toBeNull();
    expect(associationOf(committed.text)?.slice(1)).toEqual([freshId, 'none']);
    // An ordinary visit carries neither a ticket nor an association.
    const visit = await agent.get('/notes/new').query({ bookId: book.id }).expect(200);
    expect(ticketOf(visit.text)).toBeNull();
    expect(associationOf(visit.text)).toBeNull();
  });
});
