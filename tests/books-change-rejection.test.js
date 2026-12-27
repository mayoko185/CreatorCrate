/**
 * What the Notes routes answer when CreatorCrate Core cannot be asked about
 * the Books and Chapters, or cannot tell what a change of them did: an answer
 * always, a change that was made never told as failed, and one of unknown
 * outcome told as exactly that.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp, shelfOf, pagesOf } from './helpers/app.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { isCatalogueRequest } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';

const UNREADABLE = 'The catalogue cannot be read right now. Try again in a moment.';
const UNMADE = 'The change could not be made right now. Nothing was changed. Try again in a moment.';
const UNCONFIRMED = 'The change could not be confirmed. Check whether it was saved before trying again.';
// A request left unanswered must fail its test long before the runner does.
const ANSWER_MS = 10_000;

describe('Books and Chapters without an answer of Core', () => {
  let tmpDir;
  let db;
  let shelf;
  let agent;
  let csrfToken;
  let book;
  let empty;
  let chapter;
  let vacant;
  let note;
  // `reads` of Books fail; `submissions` are refused; `outcomes` are given as
  // unknown; `readsAfterChange` has reads fail once a change was made.
  let faults;
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(reason); };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-books-rejection-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    faults = {};
    const authentication = installationAuthentication(appDataRoot);
    const connection = issuingConnection(authentication, { database: () => db });
    const { jobRequest } = connection;
    const refused = () => new WorkerErrorResponse({ code: 'read_unavailable', message: 'internal detail', id: null });
    connection.jobRequest = async function faultyJobRequest(type, fields, { consume = (reply) => reply, ...options } = {}) {
      if (faults.reads && type === 'catalogue_books' && isCatalogueRequest(type)) throw refused();
      if (faults.submissions && type === 'job_submit' && fields.job?.kind === 'catalogue_change') throw refused();
      return jobRequest.call(this, type, fields, {
        ...options,
        consume(reply) {
          const summary = reply.result?.catalogue_change;
          if (!summary) return consume(reply);
          if (faults.readsAfterChange) faults.reads = true;
          return consume(faults.outcomes
            ? { ...reply, result: { catalogue_change: { ...summary, outcome: 'uncertain', applied: null, failure: 'internal detail' } } }
            : reply);
        },
      });
    };
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot, appDataRoot }, { authentication, nativeConnection: connection });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    shelf = shelfOf(app);
    book = shelf.createBook({ title: 'Atlas' }).id;
    empty = shelf.createBook({ title: 'Empty' }).id;
    chapter = shelf.createChapter({ bookId: book, title: 'North' }).id;
    vacant = shelf.createChapter({ bookId: book, title: 'South' }).id;
    note = pagesOf(app).createNote({ chapterId: chapter, title: 'Page', content: '' }).id;
    vi.spyOn(console, 'error').mockImplementation(() => {});
    unhandled.length = 0;
    process.on('unhandledRejection', onUnhandled);
  });

  afterEach(async () => {
    // Node reports a rejection without a handler once the turn it happened in ended.
    await new Promise((resolve) => { setImmediate(resolve); });
    process.off('unhandledRejection', onUnhandled);
    expect(unhandled).toEqual([]);
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const post = (url, fields = {}, accept = 'text/html') => agent.post(url).timeout(ANSWER_MS).set('Accept', accept)
    .type('form').send({ ...fields, _csrf: csrfToken });
  const stored = () => JSON.stringify([
    shelf.listBooks().map(({ id, title }) => [id, title]), shelf.listChapters(book).map(({ id, title }) => [id, title]),
    shelf.listBookContents(book).map(({ type, id }) => [type, id]),
  ]);

  it('answers every page that shows Books with the failed read', async () => {
    const pages = [
      '/notes', '/notes/books/new', '/notes/books/order', `/notes/books/${book}`, `/notes/books/${book}/edit`, `/notes/books/${book}/order`,
      `/notes/books/${book}/chapters/new`, `/notes/chapters/${chapter}`, `/notes/chapters/${chapter}/edit`,
      `/notes/chapters/${chapter}/notes/order`, `/notes/new?bookId=${book}`, `/notes/new?chapterId=${chapter}`, `/notes/${note}`, `/notes/${note}/edit`,
    ];
    for (const url of pages) await agent.get(url).timeout(ANSWER_MS).expect(200);
    faults.reads = true;
    for (const url of pages) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      expect([url, response.status]).toEqual([url, 503]);
      expect(response.text).toContain(UNREADABLE);
      expect(response.text).not.toContain('internal detail');
    }
  });

  it('changes no Page when what it is in cannot be read first', async () => {
    const before = JSON.stringify(db.prepare('SELECT * FROM notes').all());
    faults.reads = true;
    for (const [url, fields] of [
      [`/notes/${note}`, { title: 'Other', content: 'x' }], [`/notes/${note}/move`, { targetContainer: `book:${empty}` }], [`/notes/${note}/delete`, {}],
    ]) {
      const answered = await post(url, fields, 'application/json');
      expect([url, answered.status]).toEqual([url, 503]);
      expect(answered.body.message).toMatch(/No changes were made\.$/);
    }
    expect(JSON.stringify(db.prepare('SELECT * FROM notes').all())).toBe(before);
  });

  const CHANGES = [
    { name: 'a Book’s title', request: () => [`/notes/books/${book}`, { title: 'Maps' }], done: () => shelf.getBook(book).title === 'Maps' },
    { name: 'a Book’s deletion', request: () => [`/notes/books/${empty}/delete`], done: () => shelf.listBooks().length === 1 },
    {
      name: 'the shelf’s order', request: () => ['/notes/books/reorder', { orderedBookIds: `${empty},${book}` }],
      done: () => shelf.listBooks()[0].id === empty, unmade: /No changes were made\.$/, form: '/notes?notice=book_reorder_failed',
    },
    { name: 'a Chapter’s title', request: () => [`/notes/chapters/${chapter}`, { title: 'Up' }], done: () => shelf.getChapter(chapter).title === 'Up' },
    { name: 'a Chapter’s deletion', request: () => [`/notes/chapters/${vacant}/delete`], done: () => shelf.listChapters(book).length === 1 },
    {
      name: 'the Chapters’ order', request: () => [`/notes/books/${book}/chapters/reorder`, { orderedChapterIds: `${vacant},${chapter}` }],
      done: () => shelf.listChapters(book)[0].id === vacant, formOnly: true,
    },
    {
      name: 'the contents’ order', request: () => [`/notes/books/${book}/contents/reorder`, { orderedItems: `chapter:${vacant},chapter:${chapter}` }],
      done: () => shelf.listBookContents(book)[0].id === vacant, formOnly: true,
    },
  ];

  describe.each(CHANGES)('$name', ({ request, done, unmade, form, formOnly }) => {
    it('is told as not made while Core cannot be asked', async () => {
      const before = stored();
      faults.submissions = true;
      const page = await post(...request());
      if (form) expect([page.status, page.headers.location]).toEqual([302, form]);
      else expect(page.status).toBe(503);
      if (!formOnly) {
        const answered = await post(...[...request(), undefined].slice(0, 2), 'application/json');
        expect([500, 503]).toContain(answered.status);
        expect(answered.body.message).toMatch(unmade ?? new RegExp(`^${UNMADE}$`));
      }
      expect(stored()).toBe(before);
    });

    it('is told as unknown when Core cannot tell, never as failed', async () => {
      faults.outcomes = true;
      const page = await post(...request());
      expect(page.status).toBe(500);
      expect(page.headers.location).toBeUndefined();
      expect(page.text).not.toMatch(/No changes were made|internal detail/);
      expect(done()).toBe(true);
    });

    it.skipIf(formOnly)('is told as unknown to a dialog too', async () => {
      faults.outcomes = true;
      const answered = await post(...[...request(), undefined].slice(0, 2), 'application/json');
      expect([answered.status, answered.body.message]).toEqual([500, UNCONFIRMED]);
    });

    it('is told as made although nothing can be read afterwards', async () => {
      faults.readsAfterChange = true;
      const accept = formOnly ? 'text/html' : 'application/json';
      const answered = await post(...[...request(), undefined].slice(0, 2), accept);
      expect(answered.status).toBe(formOnly ? 302 : 200);
      expect(done()).toBe(true);
    });
  });
});
