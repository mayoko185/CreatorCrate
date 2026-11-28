// ID-04 — production Notes creation through the shared idempotent creation
// foundation: real application construction (authentication, CSRF, the
// production Notes adapters registered by createApp), real routes POST /notes
// and POST /notes/projects/:projectId, disposable SQLite databases, and the
// persisted SQLite graph inspected directly (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import http from 'node:http';
import express from 'express';
import request from 'supertest';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { ensureAuthEnablement } from '../src/auth/auth-state.js';
import { createBackupService, BackupError } from '../src/services/backup-service.js';
import { beginReplacementMaintenance } from '../src/services/managed-upload-tracker.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import {
  NOTE_PAGE_CREATE_OPERATION as PAGE, PROJECT_NOTE_CREATE_OPERATION as PROJECT_NOTE,
} from '../src/services/note-creation-operations.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken, getDisabledModeCsrf, TEST_PASSWORD, TEST_USERNAME } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const EVIDENCE_DIR = process.env.CREATION_ID04_EVIDENCE_DIR || null;

function recordEvidence(name, data) {
  if (!EVIDENCE_DIR) return;
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  fs.writeFileSync(path.join(EVIDENCE_DIR, `${name}.json`), `${JSON.stringify(data, null, 2)}\n`);
}

function insertProject(db, title, { archived = false } = {}) {
  const id = Number(db.prepare(
    `INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
     VALUES (?, ?, '', '', 'tbd', NULL, 'images')`,
  ).run(title, title.toLowerCase().replace(/\s+/g, '-')).lastInsertRowid);
  if (archived) db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(id);
  return id;
}

function insertAsset(db, projectId, filename) {
  return db.prepare(`
    INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at)
    VALUES (?, ?, ?, 'png', 'image/png', 1, 1, datetime('now'))
    RETURNING id
  `).get(projectId, filename, filename).id;
}

// A test-only seam mounted by createApp before the Notes routes: it can drop
// the response of one chosen request after the route has run (lost response).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.dropNext && req.method === 'POST' && control.dropNext(req)) {
      control.dropNext = null;
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
      res.redirect = destroy;
    }
    next();
  });
  return router;
}

describe('ID-04 production Notes creation (keyed POST /notes and POST /notes/projects/:projectId)', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let db;
  let clock;
  let control;
  let app;
  let agent;
  let csrf;
  let book;
  let chapter;
  let hostProject;
  let otherProject;

  function makeApp({ connection = db, auth = true } = {}) {
    const opts = {
      appDataRoot,
      authState: { csrfPepper: auth ? PEPPER : ensureAuthEnablement(appDataRoot).csrfPepper },
      creationOperationNow: () => clock,
      creationOperationIntegrationRouter: responseDropper(control),
    };
    if (auth) opts.authConfig = AUTH_CONFIG;
    return createApp({
      appName: 'CreatorCrate', db: connection,
      projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, opts);
  }

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const noteRow = (id) => db.prepare('SELECT * FROM notes WHERE id = ?').get(id);
  const activityCount = () => count('application_logs', "event = 'note.created'");
  const graph = () => ({
    notes: db.prepare('SELECT id, book_id, chapter_id, title, content, sort_order FROM notes ORDER BY id').all(),
    bookContents: db.prepare('SELECT book_id, item_type, item_id, sort_order FROM book_contents ORDER BY book_id, sort_order').all(),
    noteProjects: db.prepare('SELECT note_id, project_id FROM note_projects ORDER BY note_id, project_id').all(),
    noteAssets: db.prepare('SELECT note_id, asset_id FROM note_assets ORDER BY note_id, asset_id').all(),
    identities: db.prepare('SELECT note_id, operation_id FROM note_creation_operations ORDER BY note_id').all(),
    revisions: count('note_revisions'),
    relatedOrder: count('project_related_note_order'),
  });

  async function issue(operationType, scope, { as = agent, token = csrf } = {}) {
    const res = await as.post('/creation-operations').set('X-CSRF-Token', token).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const postPage = (ticket, body, { as = agent, token = csrf, json = true } = {}) => {
    let req = as.post('/notes');
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.type('form').send({ _csrf: token, ...body });
  };
  const postProject = (ticket, projectId, body, { as = agent, token = csrf, json = true } = {}) => {
    let req = as.post(`/notes/projects/${projectId}`);
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.type('form').send({ _csrf: token, ...body });
  };
  const status = (ticket, { as = agent } = {}) => as.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const closeOp = (ticket, { as = agent, token = csrf } = {}) => as.post('/creation-operations/close')
    .set('X-CSRF-Token', token).set('Idempotency-Key', ticket).send({});
  const recover = (operationType, scope, operationId, { as = agent, token = csrf } = {}) => as.post('/creation-operations/recover')
    .set('X-CSRF-Token', token).send({ operationType, scope, operationId });
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-04 injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id04-http-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openDatabase(databasePath);
    runMigrations(db, MIGRATIONS_DIR);
    clock = T0;
    control = { dropNext: null };
    app = makeApp();
    ({ agent, csrfToken: csrf } = await authenticate(app));
    book = app.locals.bookService.createBook({ title: 'Lore Book' });
    chapter = app.locals.chapterService.createChapter({ bookId: book.id, title: 'Lore Chapter' });
    hostProject = insertProject(db, 'Host Project');
    otherProject = insertProject(db, 'Other Project');
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('A — first creation and identical replay', () => {
    it('Book-root Page: one Note, one book_contents entry, connections, identity; replay returns the same Page', async () => {
      const asset = insertAsset(db, hostProject, 'a.png');
      const op = await issue(PAGE, `book:${book.id}`);
      // WP04A-4: POST /notes requires its key (was 'optional' through WP04A-3).
      expect(op).toMatchObject({ operationType: PAGE, scope: `book:${book.id}`, keyEnforcement: 'required' });
      const body = {
        bookId: String(book.id), title: 'Root page', content: '# One\n\nBody',
        'projectIds[]': [String(hostProject)], 'assetIds[]': ['', String(asset)],
      };
      const first = await postPage(op.ticket, body);
      expect(first.status, JSON.stringify(first.body)).toBe(201);
      expect(first.headers['idempotency-replayed']).toBeUndefined();
      expect(first.headers['cache-control']).toBe('no-store');
      const pageId = first.body.page.id;
      expect(first.body).toMatchObject({
        status: 'ok', message: 'Page “Root page” created.',
        page: { id: pageId, title: 'Root page', bookId: book.id, chapterId: null, url: `/notes/${pageId}` },
        values: { title: '', content: '' },
        creation: {
          disposition: 'committed', replayed: false, operationId: op.operationId,
          result: { state: 'available', location: `/notes/${pageId}` },
        },
      });
      const afterFirst = graph();
      expect(afterFirst.notes).toEqual([{ id: pageId, book_id: book.id, chapter_id: null, title: 'Root page', content: '# One\n\nBody', sort_order: 0 }]);
      expect(afterFirst.bookContents).toEqual([
        { book_id: book.id, item_type: 'chapter', item_id: chapter.id, sort_order: 0 },
        { book_id: book.id, item_type: 'page', item_id: pageId, sort_order: 1 },
      ]);
      expect(afterFirst.noteProjects).toEqual([{ note_id: pageId, project_id: hostProject }]);
      expect(afterFirst.noteAssets).toEqual([{ note_id: pageId, asset_id: asset }]);
      expect(afterFirst.identities).toEqual([{ note_id: pageId, operation_id: op.operationId }]);
      expect(afterFirst.revisions).toBe(0);
      const receipt = opRow(op.operationId);
      expect(receipt).toMatchObject({ state: 'committed', operation_type: PAGE, target_scope: `book:${book.id}` });
      expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'note', id: pageId, key: op.operationId }]);
      expect(activityCount()).toBe(1);

      const replay = await postPage(op.ticket, { ...body, _csrf: csrf });
      expect(replay.status).toBe(200);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(replay.body).toMatchObject({
        message: 'Page “Root page” was already created.', page: { id: pageId },
        creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
      });
      expect(graph()).toEqual(afterFirst);
      expect(opRow(op.operationId)).toEqual(receipt);
      expect(activityCount()).toBe(1);
      recordEvidence('A-book-root', { operation: receipt, graph: afterFirst, replayStatus: replay.status });
    });

    it('Chapter Page: one Note appended within the Chapter; replay does not reorder or append', async () => {
      const existing = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Existing' });
      const op = await issue(PAGE, `chapter:${chapter.id}`);
      const body = { chapterId: String(chapter.id), title: 'Chapter page', content: 'x' };
      const first = await postPage(op.ticket, body).expect(201);
      const pageId = first.body.page.id;
      expect(first.body.page).toMatchObject({ bookId: book.id, chapterId: chapter.id });
      expect(noteRow(pageId)).toMatchObject({ book_id: book.id, chapter_id: chapter.id, sort_order: 1 });
      expect(noteRow(existing.id).sort_order).toBe(0);
      const snapshot = graph();
      expect(snapshot.bookContents).toEqual([{ book_id: book.id, item_type: 'chapter', item_id: chapter.id, sort_order: 0 }]);
      const replay = await postPage(op.ticket, body).expect(200);
      expect(replay.body.page.id).toBe(pageId);
      expect(graph()).toEqual(snapshot);
      expect(activityCount()).toBe(2);
      recordEvidence('A-chapter', { operation: opRow(op.operationId), graph: snapshot });
    });

    it('Project Create Note: authoritative host, selected location, Project Assets; replay returns the same Note', async () => {
      const a = insertAsset(db, hostProject, 'a.png');
      const b = insertAsset(db, hostProject, 'b.png');
      const op = await issue(PROJECT_NOTE, `project:${hostProject}`);
      // WP04A-3: this route family requires a key (POST /notes stays optional).
      expect(op).toMatchObject({ operationType: PROJECT_NOTE, scope: `project:${hostProject}`, keyEnforcement: 'required' });
      const body = { title: 'Project note', content: 'Notes', targetContainer: `chapter:${chapter.id}`, 'assetIds[]': [String(b), String(a)] };
      const first = await postProject(op.ticket, hostProject, body).expect(201);
      const noteId = first.body.page.id;
      expect(first.body).toMatchObject({
        message: 'Note “Project note” created.',
        page: { id: noteId, bookId: book.id, chapterId: chapter.id, projectIds: [hostProject], assetIds: [a, b] },
        project: { id: hostProject, url: `/projects/${hostProject}` },
        creation: { disposition: 'committed', replayed: false },
      });
      const snapshot = graph();
      expect(snapshot.noteProjects).toEqual([{ note_id: noteId, project_id: hostProject }]);
      expect(snapshot.noteAssets).toEqual([{ note_id: noteId, asset_id: a }, { note_id: noteId, asset_id: b }]);
      // A new Note gets no project-specific rank: it follows the ranked ones in hierarchy order.
      expect(snapshot.relatedOrder).toBe(0);
      expect(app.locals.noteService.listRelatedNotesForProject(hostProject).notes.map((n) => n.id)).toEqual([noteId]);
      const replay = await postProject(op.ticket, hostProject, body).expect(200);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(replay.body.page.id).toBe(noteId);
      expect(graph()).toEqual(snapshot);
      expect(activityCount()).toBe(1);
      recordEvidence('A-project', { operation: opRow(op.operationId), graph: snapshot });
    });
  });

  it('B — identical content under two operations creates two Pages with independent ordering', async () => {
    // WP04A-F3: New Page issuance is exclusive per owner and parent, so the
    // second operation is issued once the first has committed.
    const one = await issue(PAGE, `book:${book.id}`);
    const body = { bookId: String(book.id), title: 'Same', content: 'Same body' };
    const a = await postPage(one.ticket, body).expect(201);
    const two = await issue(PAGE, `book:${book.id}`);
    const b = await postPage(two.ticket, body).expect(201);
    expect(a.body.page.id).not.toBe(b.body.page.id);
    expect(graph().bookContents.filter((row) => row.item_type === 'page').map((row) => [row.item_id, row.sort_order]))
      .toEqual([[a.body.page.id, 1], [b.body.page.id, 2]]);
    expect(count('notes')).toBe(2);
    expect(count('note_creation_operations')).toBe(2);
  });

  it('C — a changed payload under the same operation is refused with no additional writes', async () => {
    const p1 = insertAsset(db, hostProject, 'p1.png');
    const p2 = insertAsset(db, hostProject, 'p2.png');
    const op = await issue(PAGE, `book:${book.id}`);
    const base = {
      bookId: String(book.id), title: 'Original', content: 'Body',
      'projectIds[]': [String(hostProject)], 'assetIds[]': [String(p1)],
    };
    await postPage(op.ticket, base).expect(201);
    const committed = graph();
    const receipt = opRow(op.operationId);
    const variants = [
      { title: 'Changed' }, { title: 'Original ' }, { content: 'Body\n' }, { content: 'Body\r\n' },
      { 'projectIds[]': [String(hostProject), String(otherProject)] }, { 'projectIds[]': [] },
      { 'assetIds[]': [String(p1), String(p2)] }, { 'assetIds[]': [String(p2)] },
    ];
    for (const variant of variants) {
      const res = await postPage(op.ticket, { ...base, ...variant });
      expect(res.status, JSON.stringify(variant)).toBe(409);
      expect(res.body).toMatchObject({ code: 'CREATION_PAYLOAD_MISMATCH', creation: { disposition: 'payload-mismatch' } });
    }
    // A changed placement is a different scope: the ticket cannot target it.
    const moved = await postPage(op.ticket, { ...base, bookId: undefined, chapterId: String(chapter.id) });
    expect(moved.status).toBe(400);
    expect(moved.body.code).toBe('CREATION_KEY_MISMATCH');
    // Connection sets are unordered in the domain: a reordered/duplicated set is the same intent.
    const reordered = await postPage(op.ticket, { ...base, 'projectIds[]': [String(hostProject), String(hostProject)] });
    expect(reordered.status).toBe(200);
    expect(graph()).toEqual(committed);
    expect(opRow(op.operationId)).toEqual(receipt);

    // Project route: changed location and changed assets are mismatches; a
    // contradicting host is refused before admission.
    const pop = await issue(PROJECT_NOTE, `project:${hostProject}`);
    const pbase = { title: 'P', targetContainer: `book:${book.id}`, 'assetIds[]': [String(p1)] };
    await postProject(pop.ticket, hostProject, pbase).expect(201);
    const projectCommitted = graph();
    expect((await postProject(pop.ticket, hostProject, { ...pbase, targetContainer: `chapter:${chapter.id}` })).status).toBe(409);
    expect((await postProject(pop.ticket, hostProject, { ...pbase, 'assetIds[]': [String(p2)] })).status).toBe(409);
    expect((await postProject(pop.ticket, hostProject, { ...pbase, title: 'Q' })).status).toBe(409);
    const foreignHost = await postProject(pop.ticket, hostProject, { ...pbase, 'projectIds[]': [String(otherProject)] });
    expect(foreignHost.status).toBe(400);
    expect(foreignHost.body.creation).toMatchObject({ disposition: 'input-invalid', fields: { projectIds: expect.any(String) } });
    // Repeating the host (or the Book of the location) is the same intent.
    expect((await postProject(pop.ticket, hostProject, { ...pbase, projectId: String(hostProject), bookId: String(book.id) })).status).toBe(200);
    expect(graph()).toEqual(projectCommitted);
    // A ticket of one route family cannot run on the other.
    const wrongRoute = await postPage(pop.ticket, base);
    expect(wrongRoute.status).toBe(400);
    expect(wrongRoute.body.code).toBe('CREATION_KEY_MISMATCH');
    expect(graph()).toEqual(projectCommitted);
  });

  it('D — exact Markdown source and title are persisted and fingerprinted byte for byte', async () => {
    const cases = [
      ['empty', ''],
      ['blank-lines', '\n\n# Title\n\nBody\n\n\n'],
      ['trailing-space', 'line with two spaces  \nnext\t\n'],
      ['tabs', '\tindented\n\t\tdeeper'],
      ['unicode', 'café — ✓ 日本語 🎉 é'],
      ['fence', '```js\n  const x = 1;   \n```\n    code block\n'],
      ['html-like', '<script>alert(1)</script>\n<!-- c -->\n<div a="b">&amp;</div>'],
      ['crlf', 'one\r\ntwo\r\n\r\nthree'],
      ['cr', 'one\rtwo\r'],
      ['mixed', 'a\nb\r\nc\rd'],
    ];
    const evidence = [];
    for (const [name, content] of cases) {
      const op = await issue(PAGE, `book:${book.id}`);
      const res = await postPage(op.ticket, { bookId: String(book.id), title: `Case ${name}`, content }).expect(201);
      const stored = db.prepare('SELECT content, hex(content) AS hex FROM notes WHERE id = ?').get(res.body.page.id);
      expect(stored.content, name).toBe(content);
      expect(stored.hex).toBe(Buffer.from(content, 'utf8').toString('hex').toUpperCase());
      evidence.push({ name, noteId: res.body.page.id, hex: stored.hex, fingerprint: opRow(op.operationId).payload_fingerprint });
      // Any distinct source is a distinct submission.
      if (content !== '') {
        const altered = await postPage(op.ticket, { bookId: String(book.id), title: `Case ${name}`, content: content.replace(/\r\n|\r|\n/g, '\n') + (content.includes('\r') ? '' : ' ') });
        expect(altered.status, name).toBe(409);
      }
    }
    // Missing content creates an empty Page and is the same intent as ''.
    const missing = await issue(PAGE, `book:${book.id}`);
    const created = await postPage(missing.ticket, { bookId: String(book.id), title: 'No content' }).expect(201);
    expect(noteRow(created.body.page.id).content).toBe('');
    expect((await postPage(missing.ticket, { bookId: String(book.id), title: 'No content', content: '' })).status).toBe(200);
    expect((await postPage(missing.ticket, { bookId: String(book.id), title: 'No content', content: ' ' })).status).toBe(409);
    // The submitted title string is the identity; the domain trims what it stores.
    const padded = await issue(PAGE, `book:${book.id}`);
    const pres = await postPage(padded.ticket, { bookId: String(book.id), title: '  Padded  ' }).expect(201);
    expect(noteRow(pres.body.page.id).title).toBe('Padded');
    expect((await postPage(padded.ticket, { bookId: String(book.id), title: 'Padded' })).status).toBe(409);
    // Every distinct submission has its own fingerprint.
    expect(new Set(evidence.map((e) => e.fingerprint)).size).toBe(evidence.length);
    // Repeated or ill-formed scalar fields are refused before admission.
    const ambiguous = await issue(PAGE, `book:${book.id}`);
    const repeated = await postPage(ambiguous.ticket, { bookId: String(book.id), title: 'A', content: ['x', 'y'] });
    expect(repeated.status).toBe(400);
    expect(repeated.body.creation).toMatchObject({ disposition: 'input-invalid', fields: { content: expect.any(String) } });
    const lone = await agent.post('/notes').set('Accept', 'application/json').set('Idempotency-Key', ambiguous.ticket)
      .set('X-CSRF-Token', csrf).send({ bookId: String(book.id), title: 'A', content: 'bad \ud800' });
    expect(lone.status).toBe(400);
    expect(opRow(ambiguous.operationId).state).toBe('issued');
    recordEvidence('D-exact-source', evidence);
  });

  it('E — a lost committed response is recovered by status, identical retry and a verification-only ticket', async () => {
    const op = await issue(PAGE, `chapter:${chapter.id}`);
    const body = { chapterId: String(chapter.id), title: 'Lost', content: 'Lost\r\nresponse' };
    control.dropNext = (req) => req.path === '/notes';
    await expect(postPage(op.ticket, body)).rejects.toThrow();
    const afterLoss = graph();
    expect(afterLoss.notes).toHaveLength(1);
    const pageId = afterLoss.notes[0].id;
    expect(opRow(op.operationId).state).toBe('committed');

    const read = await status(op.ticket).expect(200);
    expect(read.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { id: pageId } } });
    const retry = await postPage(op.ticket, body).expect(200);
    expect(retry.body.page.id).toBe(pageId);

    const recovered = await recover(PAGE, `chapter:${chapter.id}`, op.operationId).expect(200);
    expect(recovered.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(recovered.body.creation.recoveryTicket).toBeUndefined();
    // An admitted-but-unconfirmed operation recovers a verification-only ticket.
    const pending = await issue(PAGE, `chapter:${chapter.id}`);
    injectFailure('lost_pending', 'AFTER INSERT ON note_creation_operations');
    await postPage(pending.ticket, { ...body, title: 'Pending' }).expect(500);
    removeFailure('lost_pending');
    const verify = await recover(PAGE, `chapter:${chapter.id}`, pending.operationId).expect(200);
    expect(verify.body.creation).toMatchObject({ disposition: 'accepted', bound: true });
    expect(verify.body.creation.recoveryTicket).toMatch(/^ccr1\./);
    expect((await postPage(verify.body.creation.recoveryTicket, { ...body, title: 'Wrong' })).status).toBe(409);
    const verified = await postPage(verify.body.creation.recoveryTicket, { ...body, title: 'Pending' }).expect(201);
    expect(count('notes')).toBe(2);
    expect(count('note_creation_operations')).toBe(2);
    expect(activityCount()).toBe(2);
    // A verification-only ticket can never bind an unadmitted operation.
    const unbound = await issue(PAGE, `chapter:${chapter.id}`);
    const unboundRecovery = await recover(PAGE, `chapter:${chapter.id}`, unbound.operationId).expect(200);
    const refused = await postPage(unboundRecovery.body.creation.recoveryTicket, { ...body, title: 'Claim' });
    expect(refused.status).toBe(409);
    expect(refused.body.code).toBe('CREATION_ORIGINAL_UNVERIFIED');
    expect(opRow(unbound.operationId).state).toBe('issued');
    expect(count('notes')).toBe(2);
    // The native recovery page lists the Notes operations with their target.
    const page = await agent.get('/creation-operations/recovery').query({ operationType: PAGE, scope: `chapter:${chapter.id}` }).expect(200);
    expect(page.text).toContain('Chapter “Lore Book / Lore Chapter”');
    expect(page.text).toContain(`/notes/${pageId}`);
    expect(page.text).not.toContain(op.ticket);
    recordEvidence('E-lost-response', { committed: opRow(op.operationId), verified: opRow(pending.operationId), verifiedPageId: verified.body.page.id, graph: graph() });
  });

  describe('F — rollback after significant writes keeps the accepted fingerprint', () => {
    const points = [
      ['after_note_insert', 'AFTER INSERT ON note_projects'],
      ['after_connections', 'AFTER INSERT ON book_contents'],
      ['after_placement', 'AFTER INSERT ON note_creation_operations'],
      ['before_receipt', "BEFORE UPDATE ON creation_operations WHEN NEW.state = 'committed'"],
    ];
    for (const [name, on] of points) {
      it(`Book-root Page — ${name}`, async () => {
        const asset = insertAsset(db, hostProject, `${name}.png`);
        const op = await issue(PAGE, `book:${book.id}`);
        const body = { bookId: String(book.id), title: name, 'projectIds[]': [String(hostProject)], 'assetIds[]': [String(asset)] };
        const before = graph();
        injectFailure(name, on);
        const failed = await postPage(op.ticket, body);
        expect(failed.status).toBe(500);
        expect(failed.body).toMatchObject({ code: 'CREATION_NOT_COMMITTED', creation: { disposition: 'execution-failed' } });
        expect(graph()).toEqual(before);
        const accepted = opRow(op.operationId);
        expect(accepted).toMatchObject({ state: 'accepted' });
        expect(accepted.payload_fingerprint).toMatch(/^[0-9a-f]{64}$/);
        // Still failing: still nothing.
        expect((await postPage(op.ticket, body)).status).toBe(500);
        removeFailure(name);
        expect((await postPage(op.ticket, { ...body, title: `${name} changed` })).status).toBe(409);
        expect(graph()).toEqual(before);
        const retried = await postPage(op.ticket, body).expect(201);
        const after = graph();
        expect(after.notes).toHaveLength(before.notes.length + 1);
        expect(after.identities).toEqual([{ note_id: retried.body.page.id, operation_id: op.operationId }]);
        expect(after.noteProjects).toEqual([{ note_id: retried.body.page.id, project_id: hostProject }]);
        expect(after.noteAssets).toEqual([{ note_id: retried.body.page.id, asset_id: asset }]);
        expect(after.bookContents.filter((row) => row.item_type === 'page')).toHaveLength(1);
        expect(opRow(op.operationId).payload_fingerprint).toBe(accepted.payload_fingerprint);
        expect(activityCount()).toBe(1);
        recordEvidence(`F-${name}`, { accepted, committed: opRow(op.operationId), graph: after });
      });
    }

    it('Project Note in a Chapter — failure after the Asset connection', async () => {
      const asset = insertAsset(db, hostProject, 'x.png');
      const op = await issue(PROJECT_NOTE, `project:${hostProject}`);
      const body = { title: 'Rolled', targetContainer: `chapter:${chapter.id}`, 'assetIds[]': [String(asset)] };
      injectFailure('project_assets', 'AFTER INSERT ON note_assets');
      const before = graph();
      expect((await postProject(op.ticket, hostProject, body)).status).toBe(500);
      expect(graph()).toEqual(before);
      removeFailure('project_assets');
      await postProject(op.ticket, hostProject, body).expect(201);
      expect(count('notes')).toBe(1);
      expect(count('note_assets')).toBe(1);
      expect(count('note_projects')).toBe(1);
    });
  });

  it('G — eligibility is re-checked at execution; refusals write nothing and are definitive', async () => {
    const asset = insertAsset(db, hostProject, 'g.png');
    // Parent deleted after admission (admitted by a rolled-back attempt).
    const doomed = app.locals.chapterService.createChapter({ bookId: book.id, title: 'Doomed' });
    const op1 = await issue(PAGE, `chapter:${doomed.id}`);
    injectFailure('g_hold', 'AFTER INSERT ON note_creation_operations');
    await postPage(op1.ticket, { chapterId: String(doomed.id), title: 'Late' }).expect(500);
    removeFailure('g_hold');
    app.locals.chapterService.deleteChapter(doomed.id);
    const before = graph();
    const refused = await postPage(op1.ticket, { chapterId: String(doomed.id), title: 'Late' });
    expect(refused.status).toBe(422);
    expect(refused.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'CHAPTER_NOT_FOUND', replayed: false });
    expect(graph()).toEqual(before);
    expect(opRow(op1.operationId)).toMatchObject({ state: 'rejected', outcome_code: 'CHAPTER_NOT_FOUND' });
    const replay = await postPage(op1.ticket, { chapterId: String(doomed.id), title: 'Late' });
    expect(replay.status).toBe(422);
    expect(replay.headers['idempotency-replayed']).toBe('true');

    // Asset moved to another Project after admission.
    const op2 = await issue(PROJECT_NOTE, `project:${hostProject}`);
    injectFailure('g_hold2', 'AFTER INSERT ON note_creation_operations');
    const pbody = { title: 'Asset moved', targetContainer: `book:${book.id}`, 'assetIds[]': [String(asset)] };
    await postProject(op2.ticket, hostProject, pbody).expect(500);
    removeFailure('g_hold2');
    db.prepare('UPDATE assets SET project_id = ? WHERE id = ?').run(otherProject, asset);
    const moved = await postProject(op2.ticket, hostProject, pbody);
    expect(moved.status).toBe(422);
    expect(moved.body).toMatchObject({ errors: { assetIds: expect.stringContaining('does not belong') }, creation: { outcomeCode: 'NOTE_INVALID', fields: { assetIds: expect.any(String) } } });
    expect(graph()).toEqual(before);

    // Host Project deleted after admission.
    const gone = insertProject(db, 'Gone Project');
    const op3 = await issue(PROJECT_NOTE, `project:${gone}`);
    injectFailure('g_hold3', 'AFTER INSERT ON note_creation_operations');
    await postProject(op3.ticket, gone, { title: 'Orphan', targetContainer: `book:${book.id}` }).expect(500);
    removeFailure('g_hold3');
    db.prepare('DELETE FROM projects WHERE id = ?').run(gone);
    const orphan = await postProject(op3.ticket, gone, { title: 'Orphan', targetContainer: `book:${book.id}` });
    expect(orphan.status).toBe(422);
    expect(orphan.body.creation.outcomeCode).toBe('PROJECT_NOT_FOUND');

    // Domain validation (empty title after trim) and a Chapter of another Book.
    const op4 = await issue(PAGE, `book:${book.id}`);
    const blank = await postPage(op4.ticket, { bookId: String(book.id), title: '   ' });
    expect(blank.status).toBe(422);
    expect(blank.body).toMatchObject({ errors: { title: 'Title is required.' }, creation: { fields: { title: 'Title is required.' } } });
    const otherBook = app.locals.bookService.createBook({ title: 'Other Book' });
    const op5 = await issue(PROJECT_NOTE, `project:${hostProject}`);
    const mismatch = await postProject(op5.ticket, hostProject, { title: 'M', targetContainer: `chapter:${chapter.id}`, bookId: String(otherBook.id) });
    expect(mismatch.status).toBe(422);
    expect(mismatch.body.creation.outcomeCode).toBe('BOOK_CHAPTER_MISMATCH');

    // Archived Projects stay eligible for Notes (existing rule).
    const archived = insertProject(db, 'Archived Project', { archived: true });
    const op6 = await issue(PROJECT_NOTE, `project:${archived}`);
    await postProject(op6.ticket, archived, { title: 'Archived ok', targetContainer: `book:${book.id}` }).expect(201);
    expect(graph().notes).toHaveLength(1);
    expect(count('note_creation_operations')).toBe(1);

    // Issuance requires an existing target.
    expect((await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: PAGE, scope: 'chapter:9999' })).status).toBe(404);
    expect((await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: PROJECT_NOTE, scope: 'project:9999' })).status).toBe(404);
    expect((await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: PAGE, scope: 'book:01' })).status).toBe(400);
  });

  describe('H — cancellation', () => {
    async function sessionCookie() {
      const page = await request(app).get('/login').expect(200);
      const anon = page.headers['set-cookie'].map((c) => c.split(';')[0]).join('; ');
      const login = await request(app).post('/login').set('Cookie', anon).type('form')
        .send({ username: TEST_USERNAME, password: TEST_PASSWORD, _csrf: extractCsrfToken(page.text) }).expect(302);
      const cookie = login.headers['set-cookie'].map((c) => c.split(';')[0]).filter((c) => !c.endsWith('=')).join('; ');
      const form = await request(app).get('/projects/new').set('Cookie', cookie).expect(200);
      return { cookie, token: extractCsrfToken(form.text) };
    }

    it('Close while the original delivery is held before admission: zero Notes', async () => {
      const server = http.createServer(app);
      await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
      try {
        const { cookie, token } = await sessionCookie();
        const op = await issue(PAGE, `book:${book.id}`);
        const payload = new URLSearchParams({ _csrf: token, bookId: String(book.id), title: 'Held', content: 'Held body' }).toString();
        const responded = new Promise((resolve, reject) => {
          const req = http.request({
            host: '127.0.0.1', port: server.address().port, path: '/notes', method: 'POST',
            headers: {
              Cookie: cookie, Accept: 'application/json', 'Idempotency-Key': op.ticket,
              'Content-Type': 'application/x-www-form-urlencoded', 'Content-Length': Buffer.byteLength(payload),
            },
          }, (res) => {
            let text = '';
            res.on('data', (chunk) => { text += chunk; });
            res.on('end', () => resolve({ status: res.statusCode, body: JSON.parse(text) }));
          });
          req.on('error', reject);
          req.write(payload.slice(0, 10));
          // The original request is now held (body incomplete) before admission.
          closeOp(op.ticket).then((closed) => {
            expect(closed.status).toBe(200);
            expect(closed.body.creation).toMatchObject({ disposition: 'closed', outcomeCode: 'CLOSED_BY_OWNER' });
            req.end(payload.slice(10));
          }, reject);
        });
        const original = await responded;
        expect(original.status).toBe(409);
        expect(original.body.creation.disposition).toBe('closed');
        expect(count('notes')).toBe(0);
        expect(opRow(op.operationId)).toMatchObject({ state: 'closed', payload_fingerprint: null });
      } finally {
        await new Promise((resolve) => server.close(resolve));
      }
    });

    it('Close after the creation committed returns the committed result', async () => {
      const op = await issue(PAGE, `book:${book.id}`);
      const created = await postPage(op.ticket, { bookId: String(book.id), title: 'Won' }).expect(201);
      const closed = await closeOp(op.ticket).expect(200);
      expect(closed.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { id: created.body.page.id } } });
      expect(opRow(op.operationId).state).toBe('committed');
      // An admitted, rolled-back operation is closed and can never execute afterwards.
      const pending = await issue(PAGE, `book:${book.id}`);
      injectFailure('h_hold', 'AFTER INSERT ON note_creation_operations');
      await postPage(pending.ticket, { bookId: String(book.id), title: 'Fenced' }).expect(500);
      removeFailure('h_hold');
      expect((await closeOp(pending.ticket).expect(200)).body.creation.disposition).toBe('closed');
      expect((await postPage(pending.ticket, { bookId: String(book.id), title: 'Fenced' })).status).toBe(409);
      expect(count('notes')).toBe(1);
    });
  });

  describe('I — deleted results and stable identity', () => {
    it('a deleted Page is recognized, never recreated; a reused numeric id is never returned', async () => {
      const op = await issue(PAGE, `book:${book.id}`);
      const body = { bookId: String(book.id), title: 'Deleted later' };
      const created = await postPage(op.ticket, body).expect(201);
      const pageId = created.body.page.id;
      app.locals.noteService.deleteNote(pageId);
      expect(count('note_creation_operations')).toBe(0);
      const replay = await postPage(op.ticket, body).expect(200);
      expect(replay.body).toMatchObject({ message: 'This Page was created, but it has since been deleted.', creation: { disposition: 'committed', result: { state: 'deleted' } } });
      expect(replay.body.page).toBeUndefined();
      expect(count('notes')).toBe(0);
      // A rebuild-style sequence reset lets another Page take the same id.
      db.prepare("UPDATE sqlite_sequence SET seq = ? WHERE name = 'notes'").run(pageId - 1);
      const impostor = app.locals.noteService.createNote({ bookId: book.id, title: 'Unrelated' });
      expect(impostor.id).toBe(pageId);
      const again = await postPage(op.ticket, body).expect(200);
      expect(again.body.creation.result).toEqual({ state: 'deleted' });
      expect((await status(op.ticket).expect(200)).body.creation.result).toEqual({ state: 'deleted' });
      // The same holds for a keyed impostor with its own operation.
      app.locals.noteService.deleteNote(impostor.id);
      db.prepare("UPDATE sqlite_sequence SET seq = ? WHERE name = 'notes'").run(pageId - 1);
      const op2 = await issue(PAGE, `book:${book.id}`);
      const keyedImpostor = await postPage(op2.ticket, { bookId: String(book.id), title: 'Keyed impostor' }).expect(201);
      expect(keyedImpostor.body.page.id).toBe(pageId);
      expect((await postPage(op.ticket, body).expect(200)).body.creation.result).toEqual({ state: 'deleted' });
      expect((await postPage(op2.ticket, { bookId: String(book.id), title: 'Keyed impostor' }).expect(200)).body.page.id).toBe(pageId);
      recordEvidence('I-reused-id', { original: opRow(op.operationId), impostor: opRow(op2.operationId), graph: graph() });
    });

    it('Page deletion Undo restores the original Page with its result identity', async () => {
      const op = await issue(PAGE, `chapter:${chapter.id}`);
      const body = { chapterId: String(chapter.id), title: 'Undone', content: 'Keep\r\nme' };
      const created = await postPage(op.ticket, body).expect(201);
      const pageId = created.body.page.id;
      const noteService = app.locals.noteService;
      const ownerKey = noteService.deriveNoteDeletionOwnerKey({ kind: 'session', identity: 'id04-test-session' });
      const deletionId = 'a'.repeat(64);
      noteService.deleteNoteWithUndo(pageId, { deletionId, ownerKey });
      expect((await postPage(op.ticket, body).expect(200)).body.creation.result).toEqual({ state: 'deleted' });
      const { undoToken } = noteService.issueNoteDeletionUndoAction(deletionId, { ownerKey });
      noteService.restoreDeletedNote(deletionId, { ownerKey, undoToken });
      expect(db.prepare('SELECT note_id, operation_id FROM note_creation_operations').all()).toEqual([{ note_id: pageId, operation_id: op.operationId }]);
      const replay = await postPage(op.ticket, body).expect(200);
      expect(replay.body.page).toMatchObject({ id: pageId, title: 'Undone' });
      expect(noteRow(pageId).content).toBe('Keep\r\nme');
      expect(count('notes')).toBe(1);
      // Ordinary editing keeps the identity.
      noteService.updateNote(pageId, { title: 'Renamed', content: 'Edited' });
      expect((await postPage(op.ticket, body).expect(200)).body.page).toMatchObject({ id: pageId, title: 'Renamed' });
    });
  });

  describe('J — authorization', () => {
    it('another operator, another visitor, wrong scope and wrong type never see or create anything', async () => {
      const op = await issue(PAGE, `book:${book.id}`);
      const body = { bookId: String(book.id), title: 'Mine' };
      await postPage(op.ticket, body).expect(201);
      const before = graph();
      // Another operator (same installation): the ticket and its receipt are concealed.
      const orchestrator = app.locals.creationOperationOrchestrator;
      const otherOwner = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'someone-else' } });
      expect(orchestrator.status({ ticket: op.ticket, ownerKey: otherOwner })).toEqual({ disposition: 'not-found' });
      expect(orchestrator.deliver({ ticket: op.ticket, ownerKey: otherOwner, operationType: PAGE, scope: `book:${book.id}`, input: body }))
        .toEqual({ disposition: 'not-found' });
      expect(orchestrator.recover({ ownerKey: otherOwner, operationType: PAGE, scope: `book:${book.id}`, operationId: op.operationId }))
        .toEqual({ disposition: 'not-found' });
      // Unauthenticated requests never reach creation.
      expect((await request(app).post('/notes').set('Accept', 'application/json').set('Idempotency-Key', op.ticket).send(body)).status).toBe(401);
      // Wrong scope (same type) and wrong type.
      const chapterTicket = (await issue(PAGE, `chapter:${chapter.id}`)).ticket;
      expect((await postPage(chapterTicket, body)).body.code).toBe('CREATION_KEY_MISMATCH');
      const projectTicket = (await issue(PROJECT_NOTE, `project:${hostProject}`)).ticket;
      expect((await postProject(projectTicket, otherProject, { title: 'X', targetContainer: `book:${book.id}` })).body.code).toBe('CREATION_KEY_MISMATCH');
      expect((await postPage(projectTicket, body)).body.code).toBe('CREATION_KEY_MISMATCH');
      // Forged ticket: concealed.
      const forged = `${op.ticket.slice(0, -4)}AAAA`;
      expect((await postPage(forged, body)).status).toBe(404);
      expect(graph()).toEqual(before);
    });

    it('disabled-mode visitors are separate owners', async () => {
      const visitorApp = makeApp({ auth: false });
      const one = await getDisabledModeCsrf(visitorApp, appDataRoot);
      const two = await getDisabledModeCsrf(visitorApp, appDataRoot);
      const op = await issue(PAGE, `book:${book.id}`, { as: one.agent, token: one.csrfToken });
      const body = { bookId: String(book.id), title: 'Visitor page' };
      await postPage(op.ticket, body, { as: one.agent, token: one.csrfToken }).expect(201);
      const stranger = await postPage(op.ticket, body, { as: two.agent, token: two.csrfToken });
      expect(stranger.status).toBe(404);
      expect(stranger.body.page).toBeUndefined();
      expect((await status(op.ticket, { as: two.agent })).status).toBe(404);
      expect((await recover(PAGE, `book:${book.id}`, op.operationId, { as: two.agent, token: two.csrfToken })).body.creation).toEqual({ disposition: 'not-found' });
      const listed = await two.agent.get('/creation-operations').query({ operationType: PAGE, scope: `book:${book.id}` }).expect(200);
      expect(listed.body.creation.operations).toEqual([]);
      expect((await postPage(op.ticket, body, { as: one.agent, token: one.csrfToken })).status).toBe(200);
      expect(count('notes')).toBe(1);
    });

    it('a committed result stays recoverable after its parent or Project is archived or deleted', async () => {
      const op = await issue(PROJECT_NOTE, `project:${hostProject}`);
      const body = { title: 'Survivor', targetContainer: `book:${book.id}` };
      const created = await postProject(op.ticket, hostProject, body).expect(201);
      db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(hostProject);
      expect((await postProject(op.ticket, hostProject, body).expect(200)).body.page.id).toBe(created.body.page.id);
      db.prepare('DELETE FROM projects WHERE id = ?').run(hostProject);
      const replay = await postProject(op.ticket, hostProject, body).expect(200);
      expect(replay.body.page).toMatchObject({ id: created.body.page.id, projectIds: [] });
      const listed = await agent.get('/creation-operations').query({ operationType: PROJECT_NOTE, scope: `project:${hostProject}` }).expect(200);
      expect(listed.body.creation.operations).toMatchObject([{ operationId: op.operationId, state: 'committed', result: { state: 'available' } }]);
      // Issuance for the deleted Project is refused.
      expect((await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: PROJECT_NOTE, scope: `project:${hostProject}` })).status).toBe(404);
    });
  });

  describe('K — expiry and restore', () => {
    it('an accepted operation retries after the first-admission deadline; an unused one expires', async () => {
      const op = await issue(PAGE, `book:${book.id}`);
      // WP04A-F3: the unused one targets the Chapter (issuance is exclusive
      // per parent, and the accepted Book operation fences its own parent).
      const unused = await issue(PAGE, `chapter:${chapter.id}`);
      const body = { bookId: String(book.id), title: 'Slow' };
      injectFailure('k_hold', 'AFTER INSERT ON note_creation_operations');
      await postPage(op.ticket, body).expect(500);
      removeFailure('k_hold');
      clock = T0 + 8 * DAY;
      await postPage(op.ticket, body).expect(201);
      const expired = await postPage(unused.ticket, { chapterId: String(chapter.id), title: 'Slow' });
      expect(expired.status).toBe(410);
      expect(expired.body.code).toBe('CREATION_OPERATION_EXPIRED');
      expect(count('notes')).toBe(1);
    });

    it('managed restore: historical results resolve, missing ones are unavailable, old-generation writes are refused', async () => {
      const backupService = createBackupService({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
      const kept = await issue(PAGE, `book:${book.id}`);
      const keptPage = await postPage(kept.ticket, { bookId: String(book.id), title: 'Kept' }).expect(201);
      const deleted = await issue(PAGE, `book:${book.id}`);
      const deletedPage = await postPage(deleted.ticket, { bookId: String(book.id), title: 'Deleted' }).expect(201);
      app.locals.noteService.deleteNote(deletedPage.body.page.id);
      const accepted = await issue(PAGE, `book:${book.id}`);
      injectFailure('k_restore', 'AFTER INSERT ON note_creation_operations');
      await postPage(accepted.ticket, { bookId: String(book.id), title: 'In flight' }).expect(500);
      removeFailure('k_restore');
      const generation = readCreationGeneration(db);
      const { filename } = await backupService.createBackup(db);
      // WP04A-F3: the accepted Book operation fences its parent; the
      // post-backup creation targets the Chapter.
      const afterBackup = await issue(PAGE, `chapter:${chapter.id}`);
      await postPage(afterBackup.ticket, { chapterId: String(chapter.id), title: 'After backup' }).expect(201);

      const connection = db;
      const owner = beginReplacementMaintenance(connection, () => db === connection && connection.open);
      try {
        db = (await backupService.restoreBackup(filename, connection, owner)).db;
      } catch (error) {
        if (error instanceof BackupError && error.db) db = error.db;
        throw error;
      } finally {
        owner.release();
      }
      expect(readCreationGeneration(db)).not.toBe(generation);
      app = makeApp({ connection: db });
      ({ agent, csrfToken: csrf } = await authenticate(app));
      const before = graph();

      const keptStatus = await status(kept.ticket).expect(200);
      expect(keptStatus.body.creation).toMatchObject({ disposition: 'historical', state: 'committed', result: { state: 'available', result: { id: keptPage.body.page.id } } });
      const keptDelivery = await postPage(kept.ticket, { bookId: String(book.id), title: 'Kept' });
      expect(keptDelivery.status).toBe(410);
      expect(keptDelivery.body.code).toBe('CREATION_TIMELINE_REPLACED');
      expect((await status(deleted.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'historical', result: { state: 'deleted' } });
      const inFlight = await postPage(accepted.ticket, { bookId: String(book.id), title: 'In flight' });
      expect(inFlight.status).toBe(410);
      expect(inFlight.body.creation).toMatchObject({ disposition: 'historical', state: 'accepted' });
      expect((await status(afterBackup.ticket).expect(200)).body.creation.disposition).toBe('replaced-timeline');
      expect((await postPage(afterBackup.ticket, { chapterId: String(chapter.id), title: 'After backup' })).status).toBe(410);
      expect(graph()).toEqual(before);
      // The restored timeline creates normally.
      const fresh = await issue(PAGE, `book:${book.id}`);
      await postPage(fresh.ticket, { bookId: String(book.id), title: 'New timeline' }).expect(201);
      recordEvidence('K-restore', { generationBefore: generation, generationAfter: readCreationGeneration(db), graph: graph() });
    });
  });

  describe('L — unkeyed callers keep their behavior', () => {
    // WP04A-4: POST /notes's last unkeyed caller (the standalone /notes/new
    // form, native) now carries the ticket its own render issued, and its
    // script-enhanced form goes through the shared controller, so
    // notes.page.create requires a key too. The ID-04 compatibility assertion
    // that unkeyed JSON (201) and native (302) requests still created a Page is
    // superseded: an unkeyed request is refused 428 CREATION_KEY_REQUIRED
    // before any domain work, with nothing created, no operation admitted and
    // no key synthesized. A native refusal shows the standalone form again
    // with the draft (and no ticket); a parent that cannot even be named is
    // refused as before (422 PAGE_PARENT_INVALID / 404).
    it('POST /notes refuses unkeyed JSON and native requests without creating anything', async () => {
      const json = await postPage(null, { bookId: String(book.id), title: 'Legacy', content: 'a\r\nb' }).expect(428);
      expect(json.headers['cache-control']).toBe('no-store');
      expect(json.body).toEqual({
        status: 'error', code: 'CREATION_KEY_REQUIRED', message: 'This creation requires a creation key.',
        creation: { disposition: 'key-required' },
      });
      const native = await postPage(null, { chapterId: String(chapter.id), title: 'Native', content: 'Kept draft' }, { json: false }).expect(428);
      expect(native.headers['content-type']).toMatch(/^text\/html/);
      expect(native.headers.location).toBeUndefined();
      expect(native.text).toContain('This form was sent without its creation key, so nothing was created.');
      expect(native.text).toContain('>Kept draft</textarea>');
      expect(native.text).toContain('value="Native"');
      expect(native.text).not.toContain('name="_creationOperation"');
      // Refused for the key alone: an invalid submission is never examined.
      expect((await postPage(null, { bookId: String(book.id), title: '' })).status).toBe(428);
      expect((await postPage(null, { chapterId: '999999', title: 'Gone' })).status).toBe(428);
      expect((await postPage(null, { title: 'No parent' }).expect(422)).body.code).toBe('PAGE_PARENT_INVALID');
      expect(count('notes')).toBe(0);
      expect(count('note_creation_operations')).toBe(0);
      expect(count('creation_operations')).toBe(0);
      expect(activityCount()).toBe(0);
    });

    // WP04A-3: the Project route family's last unkeyed caller (Project Create
    // Note's Toast UI native fallback) was retired with its CodeMirror
    // migration, so notes.project-note.create requires a key. The ID-04
    // compatibility assertion that unkeyed JSON (201) and native (302)
    // requests still created a Note is superseded: an unkeyed request is now
    // refused 428 CREATION_KEY_REQUIRED, before any domain work, with nothing
    // created, no operation admitted and no key synthesized. A Project id that
    // cannot even be parsed stays a plain 404. POST /notes (above) is
    // unaffected.
    it('POST /notes/projects/:projectId refuses unkeyed JSON and native requests without creating anything', async () => {
      const asset = insertAsset(db, hostProject, 'l.png');
      const before = graph();
      const json = await postProject(null, hostProject, { title: 'Legacy note', targetContainer: `chapter:${chapter.id}`, 'assetIds[]': [String(asset)] }).expect(428);
      expect(json.headers['cache-control']).toBe('no-store');
      expect(json.body).toEqual({
        status: 'error', code: 'CREATION_KEY_REQUIRED', message: 'This creation requires a creation key.',
        creation: { disposition: 'key-required' },
      });
      const native = await postProject(null, hostProject, { title: 'Native note', targetContainer: `book:${book.id}` }, { json: false }).expect(428);
      expect(native.headers['content-type']).toMatch(/^text\/html/);
      expect(native.text).toContain('This creation requires a creation key.');
      expect(native.headers.location).toBeUndefined();
      // Refused for the key alone: an invalid submission or a missing Project is
      // never examined, and an unparseable Project id is a plain 404.
      const foreign = insertAsset(db, otherProject, 'f.png');
      expect((await postProject(null, hostProject, { title: 'Bad', targetContainer: `book:${book.id}`, 'assetIds[]': [String(foreign)] })).status).toBe(428);
      expect((await postProject(null, 999, { title: 'X', targetContainer: `book:${book.id}` })).status).toBe(428);
      expect((await postProject(null, 'abc', { title: 'X', targetContainer: `book:${book.id}` })).status).toBe(404);
      expect(graph()).toEqual(before);
      expect(count('notes')).toBe(0);
      expect(count('creation_operations')).toBe(0);
      expect(activityCount()).toBe(0);
    });

    it('keyed native delivery redirects 303 to the created Page', async () => {
      const op = await issue(PAGE, `book:${book.id}`);
      const native = await agent.post('/notes').type('form')
        .send({ _csrf: csrf, _creationOperation: op.ticket, bookId: String(book.id), title: 'Native keyed', content: 'x\r\ny' }).expect(303);
      const id = Number(native.headers.location.split('/').pop());
      expect(noteRow(id).content).toBe('x\r\ny');
      const replay = await agent.post('/notes').type('form')
        .send({ _csrf: csrf, _creationOperation: op.ticket, bookId: String(book.id), title: 'Native keyed', content: 'x\r\ny' }).expect(303);
      expect(replay.headers.location).toBe(`/notes/${id}`);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(count('notes')).toBe(1);
    });
  });
});
