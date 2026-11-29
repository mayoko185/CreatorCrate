// ID-07.1a — coverless Book creation through the shared idempotent creation
// foundation: real application construction (authentication, CSRF, the
// production Book adapter registered by createApp), the real route
// POST /notes/books (multipart, as the New Book form submits, and URL
// encoded), disposable SQLite databases, and the persisted graph inspected
// directly (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import sharp from 'sharp';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { BOOK_CREATE_OPERATION as TYPE, BOOK_CREATE_SCOPE as SCOPE } from '../src/services/book-creation-operations.js';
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

describe('ID-07.1a coverless Book creation (keyed POST /notes/books)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const activityCount = () => count('application_logs', "event = 'book.created'");
  const graph = () => ({
    books: db.prepare('SELECT id, title, sort_order FROM books ORDER BY id').all(),
    covers: db.prepare('SELECT COUNT(*) AS n FROM managed_assets').get().n,
    identities: db.prepare('SELECT book_id, operation_id FROM book_creation_operations ORDER BY book_id').all(),
  });

  async function issue({ operationType = TYPE, scope = SCOPE } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  // The New Book form's coverless submission (index.njk + form-fields.njk), as
  // multipart without a cover part — what the creation controller sends.
  const formFields = (title) => ({
    _csrf: csrf, title, expectedCoverKind: 'none', expectedCoverId: '', coverReplacementConfirmed: 'false',
  });
  const post = (ticket, title = 'Field Notes', { json = true, extra = {}, cover = null, fields = null } = {}) => {
    let req = agent.post('/notes/books');
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    for (const [name, value] of Object.entries(fields ?? { ...formFields(title), ...extra })) req = req.field(name, value);
    if (cover) req = req.attach('cover', cover, 'cover.png');
    return req;
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.1a injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id071a-http-'));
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
    db.prepare("INSERT INTO books (title, sort_order) VALUES ('Existing', 0)").run();
  });

  afterEach(() => {
    expect(app.locals.managedUploadTracker.hasActive()).toBe(false);
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues a required-key operation for the one Book scope', async () => {
    const op = await issue();
    expect(op).toMatchObject({ operationType: TYPE, scope: 'books', keyEnforcement: 'required' });
    const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: 'book:1' });
    expect(bad.status).toBe(400);
    expect(count('books')).toBe(1);
  });

  it('first creation commits the Book with its identity and receipt; an identical replay writes nothing', async () => {
    const op = await issue();
    const first = await post(op.ticket, 'Field Notes');
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    const id = first.body.book.id;
    expect(first.body).toMatchObject({
      status: 'ok',
      message: 'Book “Field Notes” created.',
      book: { id, title: 'Field Notes', url: `/notes/books/${id}` },
      values: { title: '' },
      creation: {
        disposition: 'committed', replayed: false, operationId: op.operationId,
        result: { state: 'available', location: `/notes/books/${id}` },
      },
    });
    const afterFirst = graph();
    // Appended to the shelf order, exactly as the unkeyed path does.
    expect(afterFirst.books).toEqual([{ id: 1, title: 'Existing', sort_order: 0 }, { id, title: 'Field Notes', sort_order: 1 }]);
    expect(afterFirst.identities).toEqual([{ book_id: id, operation_id: op.operationId }]);
    expect(afterFirst.covers).toBe(0);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: 'books' });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'book', id, key: op.operationId }]);
    expect(activityCount()).toBe(1);

    const replay = await post(op.ticket, 'Field Notes');
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      message: 'Book “Field Notes” was already created.', book: { id },
      creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
    });
    expect(graph()).toEqual(afterFirst);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(activityCount()).toBe(1);
  });

  it('lost response: the same-ticket retry returns the one Book; status confirms it without writing', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === '/notes/books';
    await expect(post(op.ticket)).rejects.toThrow();
    expect(count('books')).toBe(2);
    const created = graph();
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await post(op.ticket).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body.book.id).toBe(created.books[1].id);
    expect(graph()).toEqual(created);
    expect(activityCount()).toBe(1);
  });

  it('a changed payload under the original ticket is refused (before and after commit), creating nothing', async () => {
    const op = await issue();
    await post(op.ticket, 'Field Notes').expect(201);
    const created = graph();
    // The title identity is the submitted string: a trimmed-equal title differs.
    for (const title of ['Other', ' Field Notes', 'Field Notes ']) {
      const res = await post(op.ticket, title);
      expect(res.status, title).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    expect(graph()).toEqual(created);
    // The cover-replacement fields are excluded from the identity.
    await post(op.ticket, 'Field Notes', { fields: { _csrf: csrf, title: 'Field Notes' } }).expect(200);

    const fresh = await issue();
    // Bound by an earlier attempt that rolled back: a changed retry mismatches.
    injectFailure('fail_book', 'BEFORE INSERT ON books');
    await post(fresh.ticket, 'Bound').expect(500);
    removeFailure('fail_book');
    expect((await post(fresh.ticket, 'Changed')).body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(graph()).toEqual(created);
    expect(opRow(fresh.operationId).state).toBe('accepted');
  });

  it('domain validation is a rejected receipt; malformed input admits nothing', async () => {
    const op = await issue();
    const blank = await post(op.ticket, '   ');
    expect(blank.status).toBe(422);
    expect(blank.body).toMatchObject({ code: 'CREATION_REJECTED', errors: { title: 'Title is required.' }, creation: { disposition: 'rejected', outcomeCode: 'BOOK_INVALID' } });
    expect(opRow(op.operationId).state).toBe('rejected');
    const tooLong = await issue();
    expect((await post(tooLong.ticket, 'x'.repeat(201))).body.errors.title).toMatch(/200 characters/);

    const keyed = (ticket) => agent.post('/notes/books').set('Accept', 'application/json').set('Idempotency-Key', ticket);
    // Missing title (multipart) and a repeated title (URL encoded) are the
    // adapter's input-invalid refusals; the ticket stays unused.
    for (const send of [
      (ticket) => keyed(ticket).field('_csrf', csrf),
      (ticket) => keyed(ticket).type('form').send(`_csrf=${encodeURIComponent(csrf)}&title=A&title=B`),
    ]) {
      const unused = await issue();
      const res = await send(unused.ticket);
      expect(res.status).toBe(400);
      expect(res.body.code).toBe('CREATION_INPUT_INVALID');
      expect(res.body.errors?.title).toBeTruthy();
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    // A repeated multipart field is refused by the existing parser first.
    const duplicate = await issue();
    const repeated = await keyed(duplicate.ticket).field('_csrf', csrf).field('title', 'A').field('title', 'B');
    expect(repeated.status).toBe(400);
    expect(repeated.body.code).toBe('DUPLICATE_FIELD');
    expect(opRow(duplicate.operationId).state).toBe('issued');
    expect(count('books')).toBe(1);
    expect(count('book_creation_operations')).toBe(0);
  });

  it('Book and receipt are atomic: a failure at any write rolls back everything and stays retryable', async () => {
    for (const [name, on] of [
      ['fail_book', 'BEFORE INSERT ON books'],
      ['fail_identity', 'BEFORE INSERT ON book_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const op = await issue();
      injectFailure(name, on);
      const res = await post(op.ticket, `Retry ${name}`);
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual({ books: [{ id: 1, title: 'Existing', sort_order: 0 }], covers: 0, identities: [] });
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, `Retry ${name}`).expect(201);
      expect(graph().identities).toEqual([{ book_id: retried.body.book.id, operation_id: op.operationId }]);
      db.prepare('DELETE FROM books WHERE id <> 1').run();
    }
    expect(activityCount()).toBe(3);
  });

  it('resolves results through stable identity: deleted and reused ids are never returned', async () => {
    const op = await issue();
    const first = await post(op.ticket).expect(201);
    const id = first.body.book.id;
    // Deleting the Book (it has no Chapters) removes its identity with it.
    await agent.post(`/notes/books/${id}/delete`).type('form').send({ _csrf: csrf }).expect(302);
    expect(count('book_creation_operations')).toBe(0);
    const deleted = await post(op.ticket);
    expect(deleted.status).toBe(200);
    expect(deleted.body).toMatchObject({
      message: 'This Book was created, but it has since been deleted.',
      creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } },
    });
    expect(deleted.body.book).toBeUndefined();
    // A Book under the reused id that this operation did not create is not its result.
    db.prepare("INSERT INTO books (id, title, sort_order) VALUES (?, 'Impostor', 5)").run(id);
    const reused = await post(op.ticket);
    expect(reused.body.creation.result).toEqual({ state: 'deleted' });
    expect(reused.body.book).toBeUndefined();
    expect((await status(op.ticket).expect(200)).body.creation.result).toEqual({ state: 'deleted' });
    expect(count('books')).toBe(2);
  });

  it('a keyed request with a cover is refused before admission; the unkeyed cover upload is unchanged', async () => {
    const png = await sharp({ create: { width: 20, height: 10, channels: 3, background: 'red' } }).png().toBuffer();
    const op = await issue();
    const keyed = await post(op.ticket, 'With cover', { cover: png });
    expect(keyed.status).toBe(400);
    expect(keyed.body).toMatchObject({ code: 'CREATION_INPUT_INVALID', errors: { cover: expect.any(String) } });
    expect(opRow(op.operationId).state).toBe('issued');
    expect(graph().covers).toBe(0);

    const unkeyed = await post(null, 'With cover', { cover: png });
    expect(unkeyed.status, JSON.stringify(unkeyed.body)).toBe(201);
    expect(unkeyed.body).toMatchObject({ status: 'success', message: 'Book “With cover” created.', values: { title: '' } });
    expect(unkeyed.body.creation).toBeUndefined();
    expect(graph().covers).toBe(1);
    expect(count('book_creation_operations')).toBe(0);
    // The same ticket still creates the coverless Book it was issued for.
    await post(op.ticket, 'Later').expect(201);
    expect(count('books')).toBe(3);
  });

  it('an unkeyed coverless request is answered 428 and writes nothing (no key synthesized)', async () => {
    const before = graph();
    const json = await post(null, 'Plain').expect(428);
    expect(json.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED' });
    expect(json.body.book).toBeUndefined();
    await post(null, 'Native', { json: false }).expect(428);
    await post(null, ' ', { json: false }).expect(428);
    const encoded = await agent.post('/notes/books').set('Accept', 'application/json').type('form')
      .send({ _csrf: csrf, title: 'Encoded' }).expect(428);
    expect(encoded.body.code).toBe('CREATION_KEY_REQUIRED');
    expect(graph()).toEqual(before);
    expect(count('creation_operations')).toBe(0);
    expect(activityCount()).toBe(0);
  });

  it('an invalid or mismatched ticket never falls through to an unkeyed create', async () => {
    const before = graph();
    const png = await sharp({ create: { width: 20, height: 10, channels: 3, background: 'red' } }).png().toBuffer();
    const malformed = await post('not-a-creation-key', 'Malformed');
    expect(malformed.status).toBe(400);
    expect(malformed.body.code).toBe('CREATION_KEY_INVALID');
    const malformedCover = await post('not-a-creation-key', 'Malformed cover', { cover: png });
    expect(malformedCover.status).toBe(400);
    const foreign = await issue({ operationType: 'settings.tag.create', scope: 'tags' });
    const mismatched = await post(foreign.ticket, 'Mismatched');
    expect(mismatched.status).toBeGreaterThanOrEqual(400);
    expect(mismatched.body.creation?.disposition).not.toBe('committed');
    expect(graph()).toEqual(before);
    expect(graph().covers).toBe(0);
    expect(opRow(foreign.operationId).state).toBe('issued');
  });

  it('a native keyed submission redirects to the created Book (303) and replays to it', async () => {
    const op = await issue();
    const res = await post(null, 'Native keyed', { json: false, extra: { _creationOperation: op.ticket } });
    expect(res.status).toBe(303);
    expect(res.headers.location).toMatch(/^\/notes\/books\/\d+$/);
    const again = await post(null, 'Native keyed', { json: false, extra: { _creationOperation: op.ticket } });
    expect(again.status).toBe(303);
    expect(again.headers.location).toBe(res.headers.location);
    expect(count('books')).toBe(2);
  });

  it('opts the shelf dialog and the standalone form into the controller under one session', async () => {
    const optIn = 'data-creation-operation="notes.book.create" data-creation-scope="books" data-creation-session="notes:books:create" data-creation-discover data-creation-key-required data-creation-unkeyed-file="cover"';
    const form = (html) => (html.match(/<form id="book-form"[^>]*>/)?.[0] ?? '').replace(/\s+/g, ' ');
    const shelf = await agent.get('/notes').expect(200);
    expect(form(shelf.text)).toContain('data-dialog-async="true"');
    expect(form(shelf.text)).toContain(optIn);
    const standalone = await agent.get('/notes/books/new').expect(200);
    expect(form(standalone.text)).toContain('data-dialog-async="false"');
    expect(form(standalone.text)).toContain(optIn);
    expect(standalone.text).toMatch(/<div class="error-summary" role="alert" data-dialog-error hidden><p data-dialog-error-text><\/p><\/div>/);
    expect(count('creation_operations')).toBe(0);
  });
});
