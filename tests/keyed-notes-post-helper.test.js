// WP04A-F4 — the keyed POST /notes test helper never conceals an unexpected
// issuance refusal behind an unkeyed delivery (which would surface as an
// unrelated 428 CREATION_KEY_REQUIRED). It follows only the ticket the latest
// rendered form it saw held; anything else rejects with the issuance's own
// status and code, and nothing is sent to POST /notes.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import request from 'supertest';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createApp } from './helpers/app.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { issueNotesPageTicket, keyedNotesPost, NotesPageIssuanceRefused } from './helpers/keyed-notes-post.js';
import { openTestDatabase } from './helpers/database.js';

describe('WP04A-F4 — keyedNotesPost surfaces issuance refusals', () => {
  let root;
  let db;
  let app;
  let agent;
  let csrf;
  let book;

  beforeEach(async () => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'keyed-helper-'));
    const appDataRoot = path.join(root, 'app');
    const projectsRoot = path.join(root, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(root, 'db.sqlite'));
    const authentication = installationAuthentication(appDataRoot);
    app = createApp({ db, projectsRoot }, { appDataRoot, authentication });
    agent = request.agent(app);
    book = app.locals.bookService.createBook({ title: 'Helper' }).id;
    const render = await agent.get('/notes/new').query({ bookId: book }).expect(200);
    csrf = render.text.match(/name="_csrf" value="([^"]+)"/)[1];
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  });

  const notes = () => db.prepare('SELECT count(*) AS n FROM notes').get().n;
  const receipts = () => db.prepare('SELECT state, count(*) AS n FROM creation_operations GROUP BY state ORDER BY state').all();

  it('an unexpected CREATION_UNRESOLVED for a valid scope rejects with that refusal; no unkeyed POST is sent', async () => {
    // A native preparation elsewhere (not seen by the helper) holds an unused ticket.
    await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: book, title: 'Original' }).expect(200);
    const sent = [];
    const post = agent.post.bind(agent);
    agent.post = (url) => { sent.push(url); return post(url); };
    let error;
    try {
      await keyedNotesPost(agent).type('form').set('Accept', 'application/json').send({ _csrf: csrf, bookId: book, title: 'Probe' });
    } catch (caught) {
      error = caught;
    }
    expect(error).toBeInstanceOf(NotesPageIssuanceRefused);
    expect(error.issuance).toMatchObject({ scope: `book:${book}`, status: 409, code: 'CREATION_UNRESOLVED' });
    expect(sent).toEqual(['/creation-operations']);
    expect(notes()).toBe(0);
    expect(receipts()).toEqual([{ state: 'issued', n: 1 }]);
  });

  it('a gone parent rejects with CREATION_SCOPE_NOT_FOUND instead of a concealed 428', async () => {
    await expect(keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: '999999', title: 'Gone' }))
      .rejects.toMatchObject({ issuance: { status: 404, code: 'CREATION_SCOPE_NOT_FOUND' } });
    expect(notes()).toBe(0);
  });

  it('follows the ticket of the latest rendered form it saw, and creates exactly once with it', async () => {
    // A keyed delivery that the server re-renders (422) leaves that render's ticket.
    const invalid = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(invalid.status).toBe(422);
    expect(invalid.text).toMatch(/name="_creationOperation" value="[^"]+"/);
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Followed' });
    expect(created.status).toBe(201);
    expect(notes()).toBe(1);
  });

  // WP04A-F5: a ticket consumed by a successful creation is not offered again.
  it('a rendered ticket that created its Page is consumed: a later issuance refusal is surfaced, not hidden behind a mismatch', async () => {
    const invalid = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(invalid.status).toBe(422);
    const rendered = db.prepare("SELECT operation_id FROM creation_operations WHERE state = 'issued'").get().operation_id;
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Corrected' });
    expect(created.status).toBe(201);
    expect(db.prepare('SELECT operation_id FROM note_creation_operations').get().operation_id).toBe(rendered);
    // Another unresolved operation is prepared outside the helper.
    await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: book, title: 'Outside' }).expect(200);
    const sent = [];
    const post = agent.post.bind(agent);
    agent.post = (url) => { sent.push(url); return post(url); };
    let error;
    try {
      await keyedNotesPost(agent).type('form').set('Accept', 'application/json').send({ _csrf: csrf, bookId: book, title: 'Must not run' });
    } catch (caught) {
      error = caught;
    }
    expect(error).toBeInstanceOf(NotesPageIssuanceRefused);
    expect(error.issuance).toMatchObject({ scope: `book:${book}`, status: 409, code: 'CREATION_UNRESOLVED' });
    expect(sent).toEqual(['/creation-operations']);
    expect(notes()).toBe(1);
    expect(receipts()).toEqual([{ state: 'committed', n: 1 }, { state: 'issued', n: 1 }, { state: 'rejected', n: 1 }]);
  });

  it('an issued ticket is not cached: once sent (even with an uncertain outcome) a later refusal is surfaced', async () => {
    const first = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'First' });
    expect(first.status).toBe(201);
    await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: book, title: 'Outside' }).expect(200);
    await expect(keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Second' }))
      .rejects.toMatchObject({ issuance: { status: 409, code: 'CREATION_UNRESOLVED' } });
    expect(notes()).toBe(1);
  });

  it('a rendered ticket is followed again only when the latest response rendered it again', async () => {
    const one = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(one.status).toBe(422);
    const two = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(two.status).toBe(422);
    expect(two.text).toMatch(/name="_creationOperation" value="[^"]+"/);
    // The latest render's operation is the one the next delivery uses.
    const latest = db.prepare("SELECT operation_id FROM creation_operations WHERE state = 'issued'").all();
    expect(latest).toHaveLength(1);
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Third time' });
    expect(created.status).toBe(201);
    expect(notes()).toBe(1);
    expect(db.prepare('SELECT operation_id FROM note_creation_operations').get().operation_id).toBe(latest[0].operation_id);
    expect(receipts().find((r) => r.state === 'committed')).toEqual({ state: 'committed', n: 1 });
    expect(receipts().find((r) => r.state === 'issued')).toBeUndefined();
  });

  it('a body that names no well-formed parent is still sent as written (transport subject)', async () => {
    const response = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, chapterId: 'x', title: 'Bad' });
    expect(response.status).toBe(422);
    expect(response.body.code).toBe('PAGE_PARENT_INVALID');
  });

  // WP04A-F6: a ticket the caller supplies explicitly is consumed by its
  // delivery just like one the helper issued, so it is never offered again.
  const recordPosts = () => {
    const sent = [];
    const post = agent.post.bind(agent);
    agent.post = (url) => { sent.push(url); return post(url); };
    return sent;
  };
  const refusalOf = async (builder) => {
    try {
      await builder;
    } catch (caught) {
      return caught;
    }
    return null;
  };
  const renderedTicket = (response) => response.text.match(/name="_creationOperation" value="([^"]+)"/)[1];
  const issuedIds = () => db.prepare("SELECT operation_id FROM creation_operations WHERE state = 'issued'").all().map((r) => r.operation_id);
  const createdId = () => db.prepare('SELECT operation_id FROM note_creation_operations').get().operation_id;

  it('R5: an explicitly supplied rendered ticket is consumed; a later refusal is surfaced with no keyed or unkeyed fallback POST', async () => {
    const invalid = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(invalid.status).toBe(422);
    const ticket = renderedTicket(invalid);
    const [rendered] = issuedIds();
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, _creationOperation: ticket, bookId: book, title: 'Used explicit' });
    expect(created.status).toBe(201);
    expect(createdId()).toBe(rendered);
    await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: book, title: 'Outside helper' }).expect(200);
    const sent = recordPosts();
    const error = await refusalOf(keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Probe stale explicit' }));
    expect(error).toBeInstanceOf(NotesPageIssuanceRefused);
    expect(error.issuance).toMatchObject({ scope: `book:${book}`, status: 409, code: 'CREATION_UNRESOLVED' });
    expect(sent).toEqual(['/creation-operations']);
    expect(notes()).toBe(1);
    expect(receipts()).toEqual([{ state: 'committed', n: 1 }, { state: 'issued', n: 1 }, { state: 'rejected', n: 1 }]);
  });

  it('an explicitly supplied rendered ticket whose reply is lost is consumed all the same', async () => {
    const invalid = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    const ticket = renderedTicket(invalid);
    // The server handles the delivery, but its reply never reaches the caller.
    const post = agent.post.bind(agent);
    agent.post = (url) => {
      const pending = post(url);
      if (url !== '/notes') return pending;
      const settle = pending.then.bind(pending);
      pending.then = (resolve, reject) => settle(() => { throw new Error('socket hang up'); }).then(resolve, reject);
      return pending;
    };
    await expect(keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, _creationOperation: ticket, bookId: book, title: 'Uncertain' })).rejects.toThrow('socket hang up');
    agent.post = post;
    expect(notes()).toBe(1);
    await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: book, title: 'Outside helper' }).expect(200);
    const sent = recordPosts();
    const error = await refusalOf(keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'After uncertain' }));
    expect(error).toBeInstanceOf(NotesPageIssuanceRefused);
    expect(error.issuance).toMatchObject({ status: 409, code: 'CREATION_UNRESOLVED' });
    expect(sent).toEqual(['/creation-operations']);
    expect(notes()).toBe(1);
  });

  it('an explicit delivery re-rendered by the server leaves that latest rendered ticket to follow', async () => {
    const first = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    const again = await keyedNotesPost(agent).type('form')
      .send({ _csrf: csrf, _creationOperation: renderedTicket(first), bookId: book, title: '' });
    expect(again.status).toBe(422);
    expect(again.text).toMatch(/name="_creationOperation" value="[^"]+"/);
    const latest = issuedIds();
    expect(latest).toHaveLength(1);
    const sent = recordPosts();
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Followed latest' });
    expect(created.status).toBe(201);
    expect(sent).toEqual(['/creation-operations', '/notes']);
    expect(createdId()).toBe(latest[0]);
    expect(receipts().find((r) => r.state === 'committed')).toEqual({ state: 'committed', n: 1 });
    expect(receipts().find((r) => r.state === 'issued')).toBeUndefined();
  });

  it('a distinct explicitly supplied ticket does not consume an unrelated cached rendered ticket', async () => {
    const invalid = await keyedNotesPost(agent).type('form').send({ _csrf: csrf, bookId: book, title: '' });
    expect(invalid.status).toBe(422);
    const [rendered] = issuedIds();
    // Another parent's own ticket, supplied explicitly.
    const other = app.locals.bookService.createBook({ title: 'Other' }).id;
    const otherTicket = await issueNotesPageTicket(agent, csrf, `book:${other}`);
    const elsewhere = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, _creationOperation: otherTicket, bookId: other, title: 'Elsewhere' });
    expect(elsewhere.status).toBe(201);
    // A different ticket supplied for the same parent leaves the cached one in place.
    const foreign = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, _creationOperation: otherTicket, bookId: book, title: 'Foreign ticket' });
    expect(foreign.status).toBeGreaterThanOrEqual(400);
    expect(notes()).toBe(1);
    const sent = recordPosts();
    const created = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, bookId: book, title: 'Cached still followed' });
    expect(created.status).toBe(201);
    expect(sent).toEqual(['/creation-operations', '/notes']);
    expect(notes()).toBe(2);
    expect(db.prepare('SELECT operation_id FROM note_creation_operations WHERE operation_id = ?').get(rendered)).toBeTruthy();
  });

  it('explicit missing-key transport stays a deliberate unkeyed request: no issuance, sent as written', async () => {
    const sent = recordPosts();
    // A supplied (empty) key is sent as written, never rewritten.
    const malformed = await keyedNotesPost(agent).type('form').set('Accept', 'application/json')
      .send({ _csrf: csrf, _creationOperation: '', bookId: book, title: 'Empty key' });
    expect(malformed.status).toBe(400);
    expect(malformed.body.code).toBe('CREATION_KEY_INVALID');
    // No body CSRF token: the helper issues nothing, so the request carries no key.
    const unkeyed = await keyedNotesPost(agent).type('form').set('Accept', 'application/json').set('X-CSRF-Token', csrf)
      .send({ bookId: book, title: 'No key' });
    expect(unkeyed.status).toBe(428);
    expect(unkeyed.body.code).toBe('CREATION_KEY_REQUIRED');
    expect(sent).toEqual(['/notes', '/notes']);
    expect(notes()).toBe(0);
  });
});
