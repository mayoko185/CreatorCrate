// ID-07.1b — Chapter creation through the shared idempotent creation
// foundation: real application construction (authentication, CSRF, the
// production Chapter adapter registered by createApp), the real route
// POST /notes/books/:bookId/chapters (URL encoded, as the New Chapter form
// submits), disposable SQLite databases, and the persisted graph inspected
// directly (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { CHAPTER_CREATE_OPERATION as TYPE } from '../src/services/chapter-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;

// A test-only seam mounted by createApp after body parsing: it can drop the
// response of one chosen request after the route has run (lost response).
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

describe('ID-07.1b Chapter creation (keyed POST /notes/books/:bookId/chapters)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let bookId;
  let otherBookId;

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const activityCount = () => count('application_logs', "event = 'chapter.created'");
  const graph = () => ({
    chapters: db.prepare('SELECT id, book_id, title, sort_order FROM chapters ORDER BY id').all(),
    contents: db.prepare("SELECT book_id, item_type, item_id, sort_order FROM book_contents ORDER BY book_id, sort_order").all(),
    identities: db.prepare('SELECT chapter_id, operation_id FROM chapter_creation_operations ORDER BY chapter_id').all(),
  });
  const scopeOf = (id) => `book:${id}`;

  async function issue({ operationType = TYPE, scope = scopeOf(bookId) } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, title = 'Opening', { json = true, book = bookId, fields = null, extra = {} } = {}) => {
    let req = agent.post(`/notes/books/${book}/chapters`).type('form');
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(fields ?? { _csrf: csrf, title, ...extra });
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.1b injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id071b-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    control = { dropNext: null };
    app = createApp({
      appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authState: { csrfPepper: PEPPER },
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    bookId = app.locals.bookService.createBook({ title: 'Field Book' }).id;
    otherBookId = app.locals.bookService.createBook({ title: 'Other Book' }).id;
    // An existing Chapter and a direct Page, so ordering is observable.
    app.locals.chapterService.createChapter({ bookId, title: 'Existing' });
    app.locals.noteService.createNote({ bookId, title: 'Direct Page', content: '' });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues an optional-key operation for an existing Book scope only', async () => {
    const op = await issue();
    expect(op).toMatchObject({ operationType: TYPE, scope: scopeOf(bookId), keyEnforcement: 'optional' });
    for (const scope of ['books', 'chapter:1', 'book:0', 'book:01']) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
      expect(bad.status, scope).toBe(400);
    }
    const missing = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: 'book:9999' });
    expect(missing.status).toBe(404);
    expect(missing.body.code).toBe('CREATION_SCOPE_NOT_FOUND');
  });

  it('first creation commits the Chapter, its Book contents entry, identity and receipt; a replay writes nothing', async () => {
    const before = graph();
    const op = await issue();
    const first = await post(op.ticket, 'Opening');
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    const id = first.body.chapter.id;
    expect(first.body).toMatchObject({
      status: 'ok',
      message: 'Chapter “Opening” created.',
      chapter: { id, title: 'Opening', bookId, url: `/notes/chapters/${id}` },
      values: { title: '' },
      creation: {
        disposition: 'committed', replayed: false, operationId: op.operationId,
        result: { state: 'available', location: `/notes/chapters/${id}` },
      },
    });
    const afterFirst = graph();
    // Appended exactly as the unkeyed path does: last Chapter, last contents entry.
    expect(afterFirst.chapters).toEqual([...before.chapters, { id, book_id: bookId, title: 'Opening', sort_order: 1 }]);
    const bookContents = afterFirst.contents.filter((row) => row.book_id === bookId);
    expect(bookContents.at(-1)).toEqual({ book_id: bookId, item_type: 'chapter', item_id: id, sort_order: bookContents.length - 1 });
    expect(afterFirst.contents.length).toBe(before.contents.length + 1);
    expect(afterFirst.identities).toEqual([{ chapter_id: id, operation_id: op.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: scopeOf(bookId) });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'chapter', id, key: op.operationId }]);
    expect(activityCount()).toBe(2);

    const replay = await post(op.ticket, 'Opening');
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      message: 'Chapter “Opening” was already created.', chapter: { id },
      creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
    });
    expect(graph()).toEqual(afterFirst);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(activityCount()).toBe(2);
  });

  it('lost response: the same-ticket retry returns the one Chapter; status confirms it without writing', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === `/notes/books/${bookId}/chapters`;
    await expect(post(op.ticket)).rejects.toThrow();
    const created = graph();
    expect(created.chapters).toHaveLength(2);
    expect(created.contents.filter((row) => row.item_type === 'chapter')).toHaveLength(2);
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await post(op.ticket).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body.chapter.id).toBe(created.chapters[1].id);
    expect(graph()).toEqual(created);
    expect(activityCount()).toBe(2);
  });

  it('a changed payload or another Book under the original ticket is refused, creating nothing', async () => {
    const op = await issue();
    await post(op.ticket, 'Opening').expect(201);
    const created = graph();
    // The title identity is the submitted string: a trimmed-equal title differs.
    for (const title of ['Other', ' Opening', 'Opening ']) {
      const res = await post(op.ticket, title);
      expect(res.status, title).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    // The ticket is bound to its Book: another Book's route does not take it.
    const elsewhere = await post(op.ticket, 'Opening', { book: otherBookId });
    expect(elsewhere.status).toBeGreaterThanOrEqual(400);
    expect(elsewhere.body.creation?.disposition).not.toBe('committed');
    expect(graph()).toEqual(created);

    const fresh = await issue();
    // Bound by an earlier attempt that rolled back: a changed retry mismatches.
    injectFailure('fail_chapter', 'BEFORE INSERT ON chapters');
    await post(fresh.ticket, 'Bound').expect(500);
    removeFailure('fail_chapter');
    expect((await post(fresh.ticket, 'Changed')).body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(graph()).toEqual(created);
    expect(opRow(fresh.operationId).state).toBe('accepted');
  });

  it('domain validation is a rejected receipt; malformed input admits nothing', async () => {
    const op = await issue();
    const blank = await post(op.ticket, '   ');
    expect(blank.status).toBe(422);
    expect(blank.body).toMatchObject({
      code: 'CREATION_REJECTED', errors: { title: 'Title is required.' },
      creation: { disposition: 'rejected', outcomeCode: 'CHAPTER_INVALID' },
    });
    expect(opRow(op.operationId).state).toBe('rejected');
    const tooLong = await issue();
    expect((await post(tooLong.ticket, 'x'.repeat(201))).body.errors.title).toMatch(/200 characters/);

    const raw = (ticket, body) => agent.post(`/notes/books/${bookId}/chapters`).type('form')
      .set('Accept', 'application/json').set('Idempotency-Key', ticket).send(body);
    for (const body of [`_csrf=${encodeURIComponent(csrf)}`, `_csrf=${encodeURIComponent(csrf)}&title=A&title=B`]) {
      const unused = await issue();
      const res = await raw(unused.ticket, body);
      expect(res.status, body).toBe(400);
      expect(res.body.code).toBe('CREATION_INPUT_INVALID');
      expect(res.body.errors?.title).toBeTruthy();
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    expect(count('chapters')).toBe(1);
    expect(count('chapter_creation_operations')).toBe(0);
  });

  it('a parent Book removed before execution is a definitive refusal that writes nothing', async () => {
    const emptyBook = app.locals.bookService.createBook({ title: 'Doomed' }).id;
    const op = await issue({ scope: scopeOf(emptyBook) });
    app.locals.bookService.deleteBook(emptyBook);
    const before = graph();
    const res = await post(op.ticket, 'Orphan', { book: emptyBook });
    expect(res.status).toBe(422);
    expect(res.body).toMatchObject({ code: 'CREATION_REJECTED', creation: { disposition: 'rejected', outcomeCode: 'BOOK_NOT_FOUND' } });
    expect(opRow(op.operationId).state).toBe('rejected');
    expect(graph()).toEqual(before);
    // The exact retry replays the refusal; nothing is created later either.
    const again = await post(op.ticket, 'Orphan', { book: emptyBook });
    expect(again.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'BOOK_NOT_FOUND' });
    expect(graph()).toEqual(before);
    expect(activityCount()).toBe(1);
  });

  it('Chapter, contents entry, identity and receipt are atomic: any failing write rolls back everything', async () => {
    const initial = graph();
    for (const [name, on] of [
      ['fail_chapter', 'BEFORE INSERT ON chapters'],
      ['fail_contents', 'BEFORE INSERT ON book_contents'],
      ['fail_identity', 'BEFORE INSERT ON chapter_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const op = await issue();
      injectFailure(name, on);
      const res = await post(op.ticket, `Retry ${name}`);
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual(initial);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, `Retry ${name}`).expect(201);
      expect(graph().identities).toEqual([{ chapter_id: retried.body.chapter.id, operation_id: op.operationId }]);
      app.locals.chapterService.deleteChapter(retried.body.chapter.id);
      expect(graph()).toEqual(initial);
    }
    expect(activityCount()).toBe(5);
  });

  it('resolves results through stable identity: deleted and reused ids are never returned', async () => {
    const op = await issue();
    const first = await post(op.ticket).expect(201);
    const id = first.body.chapter.id;
    // Deleting the (empty) Chapter removes its identity with it.
    app.locals.chapterService.deleteChapter(id);
    expect(count('chapter_creation_operations')).toBe(0);
    const deleted = await post(op.ticket);
    expect(deleted.status).toBe(200);
    expect(deleted.body).toMatchObject({
      message: 'This Chapter was created, but it has since been deleted.',
      creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } },
    });
    expect(deleted.body.chapter).toBeUndefined();
    // A Chapter under the reused id that this operation did not create is not its result.
    db.prepare("INSERT INTO chapters (id, book_id, title, sort_order) VALUES (?, ?, 'Impostor', 7)").run(id, bookId);
    const reused = await post(op.ticket);
    expect(reused.body.creation.result).toEqual({ state: 'deleted' });
    expect(reused.body.chapter).toBeUndefined();
    expect((await status(op.ticket).expect(200)).body.creation.result).toEqual({ state: 'deleted' });
    expect(count('chapters', "title = 'Opening'")).toBe(0);
  });

  it('unkeyed requests keep the existing path unchanged (no key synthesized, no receipt)', async () => {
    const json = await post(null, 'Plain').expect(201);
    expect(json.body).toEqual({
      status: 'success', message: 'Chapter “Plain” created.',
      chapter: { id: json.body.chapter.id, title: 'Plain', bookId, url: `/notes/chapters/${json.body.chapter.id}` },
      values: { title: '' },
    });
    const native = await post(null, 'Native', { json: false }).expect(302);
    expect(native.headers.location).toMatch(/^\/notes\/chapters\/\d+$/);
    const invalid = await post(null, ' ', { json: false }).expect(422);
    expect(invalid.text).toContain('Title is required.');
    expect((await post(null, 'Gone', { book: 9999 })).status).toBe(404);
    expect(count('creation_operations')).toBe(0);
    expect(count('chapter_creation_operations')).toBe(0);
    expect(activityCount()).toBe(3);
  });

  it('a native keyed submission redirects to the created Chapter (303) and replays to it', async () => {
    const op = await issue();
    const res = await post(null, 'Native keyed', { json: false, extra: { _creationOperation: op.ticket } });
    expect(res.status).toBe(303);
    expect(res.headers.location).toMatch(/^\/notes\/chapters\/\d+$/);
    const again = await post(null, 'Native keyed', { json: false, extra: { _creationOperation: op.ticket } });
    expect(again.status).toBe(303);
    expect(again.headers.location).toBe(res.headers.location);
    expect(count('chapters', "title = 'Native keyed'")).toBe(1);
  });

  it('opts the hosted dialog and the standalone form into the controller under one Book session', async () => {
    const optIn = `data-creation-operation="notes.chapter.create" data-creation-scope="book:${bookId}" data-creation-session="notes:chapters:book:${bookId}" data-creation-discover`;
    const form = (html) => (html.match(/<form id="chapter-form"[^>]*>/)?.[0] ?? '').replace(/\s+/g, ' ');
    const hosted = await agent.get(`/notes/books/${bookId}`).expect(200);
    expect(form(hosted.text)).toContain('data-dialog-async="true"');
    expect(form(hosted.text)).toContain(optIn);
    expect(form(hosted.text)).not.toContain('data-chapter-standalone');
    const standalone = await agent.get(`/notes/books/${bookId}/chapters/new`).expect(200);
    expect(form(standalone.text)).toContain('data-dialog-async="true"');
    expect(form(standalone.text)).toContain('data-chapter-standalone');
    expect(form(standalone.text)).toContain(optIn);
    expect(count('creation_operations')).toBe(0);
  });
});
