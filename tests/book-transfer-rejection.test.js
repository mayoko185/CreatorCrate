/**
 * What the Book routes answer when CreatorCrate Core cannot be asked about
 * covers, previews and whole Books, or cannot tell what a change of them did:
 * an answer always, a change that was made never told as failed, and one of
 * unknown outcome never told as not made.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp, pagesOf, shelfOf } from './helpers/app.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { catalogueReadsOf, isCatalogueRequest } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { createBookExportService } from '../src/services/book-export-service.js';

// A request left unanswered must fail its test long before the runner does.
const ANSWER_MS = 15_000;

describe('covers, previews and whole Books without an answer of Core', () => {
  let tmpDir;
  let db;
  let app;
  let shelf;
  let agent;
  let csrfToken;
  let ids;
  // `reads` names the reads that fail; `submissions` are refused; `outcomes`
  // are given as unknown; `readsAfterChange` fail once a change was made.
  let faults;
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(reason); };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-transfer-rejection-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    faults = { reads: [] };
    const authentication = installationAuthentication(appDataRoot);
    const connection = issuingConnection(authentication, { database: () => db });
    const { jobRequest } = connection;
    const refused = (code = 'read_unavailable') => new WorkerErrorResponse({ code, message: 'internal detail', id: null });
    connection.jobRequest = async function faultyJobRequest(type, fields, { consume = (reply) => reply, ...options } = {}) {
      if (isCatalogueRequest(type) && faults.reads.includes(fields.read)) throw refused(faults.code);
      if (faults.submissions && type === 'job_submit' && fields.job?.kind === 'catalogue_change') throw refused();
      return jobRequest.call(this, type, fields, {
        ...options,
        consume(reply) {
          const summary = reply.result?.catalogue_change;
          if (!summary) return consume(reply);
          if (faults.readsAfterChange) faults.reads = faults.readsAfterChange;
          return consume(faults.outcomes
            ? { ...reply, result: { catalogue_change: { ...summary, outcome: 'uncertain', applied: null, failure: 'internal detail' } } }
            : reply);
        },
      });
    };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, appDataRoot }, { authentication, nativeConnection: connection, appDataRoot });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    shelf = shelfOf(app);
    const project = Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, project_type)
      VALUES ('Host', 'host', '', '', 'tbd', 'images')`).run().lastInsertRowid);
    const asset = Number(db.prepare(`INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present, last_seen_at)
      VALUES (?, 'a.png', 'a.png', 'png', 'image/png', 10, '2026-01-01', 1, datetime('now'))`).run(project).lastInsertRowid);
    const [book, covered] = ['Atlas', 'Birds'].map((title) => shelf.createBook({ title }).id);
    const page = pagesOf(app).createNote({ bookId: book, title: 'Page', content: 'text' }).id;
    shelf.selectCover(covered, asset);
    ids = { project, asset, book, covered, page };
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

  const post = ([url, fields = {}], accept) => agent.post(url).timeout(ANSWER_MS).set('Accept', accept)
    .type('form').send({ ...fields, _csrf: csrfToken });
  const TABLES = [
    'books', 'notes', 'book_contents', 'book_page_preview_settings', 'book_page_preview_pages', 'book_primary_images',
  ];
  const stored = () => JSON.stringify([
    ...TABLES.map((table) => db.prepare(`SELECT * FROM ${table}`).all()),
    db.prepare("SELECT value FROM app_meta WHERE key = 'page_defaults.book_detail.navigation'").all(),
  ]);

  it('answers every page that shows covers or previews with the failed read', async () => {
    const urls = ['/notes', `/notes/books/${ids.book}`, `/notes/${ids.page}`, `/projects/${ids.project}/assets/${ids.asset}`];
    for (const url of urls) await agent.get(url).timeout(ANSWER_MS).expect(200);
    faults.reads = ['covers', 'covered', 'previews'];
    for (const url of urls) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      expect([url, response.status]).toEqual([url, 503]);
      expect(response.text).not.toContain('internal detail');
    }
  });

  it.each([
    ['read_unavailable', 503, /cannot be read right now/],
    ['read_snapshot_too_large', 422, /Select fewer Books/],
    ['read_snapshot_allocation_failed', 503, /busy/],
  ])('tells an export Core could not read (%s) as what it is', async (code, status, message) => {
    faults.reads = ['books'];
    faults.code = code;
    const response = await post(['/notes/books/export', { bookIds: String(ids.book) }], 'application/json').expect(status);
    expect(response.body).toEqual({ status: 'error', code, message: expect.stringMatching(message) });
  });

  const CHANGES = [
    { name: 'Book defaults', request: () => [`/notes/books/${ids.book}/defaults`, {
      navigation: 'expanded', previewMode: 'selected', randomPageCount: '3', selectedPageIds: String(ids.page),
    }] },
    { name: 'a cover', request: () => [`/projects/${ids.project}/assets/${ids.asset}/book-primary-image`, { bookId: ids.book }] },
    { name: 'clearing a cover', request: () => [`/projects/${ids.project}/assets/${ids.asset}/book-primary-image/remove`, { bookId: ids.covered }] },
  ];

  it.each(CHANGES)('answers $name that could not be asked for as not made', async ({ request }) => {
    const before = stored();
    faults.submissions = true;
    for (const accept of ['application/json', 'text/html']) {
      const response = await post(request(), accept);
      expect(response.status).toBeGreaterThanOrEqual(500);
      expect(response.text).not.toContain('internal detail');
      if (accept === 'application/json') expect(response.body.message).toMatch(/No changes were made|Nothing was changed/);
    }
    expect(stored()).toBe(before);
  });

  it.each(CHANGES)('never tells $name of unknown outcome as not made', async ({ request }) => {
    const before = stored();
    faults.outcomes = true;
    const response = await post(request(), 'application/json');
    expect(response.status).toBeGreaterThanOrEqual(500);
    expect(response.text).not.toMatch(/internal detail|No changes were made|Nothing was changed/);
    expect(stored()).not.toBe(before);
  });

  it.each(CHANGES)('never tells $name as failed though nothing can be read afterwards', async ({ request }) => {
    const before = stored();
    faults.readsAfterChange = ['covers', 'covered', 'previews', 'application'];
    const response = await post(request(), 'application/json');
    expect(response.status).toBeLessThan(400);
    expect(stored()).not.toBe(before);
  });

  it('tells a saved Book as saved though its cover cannot be read', async () => {
    faults.reads = ['covers'];
    const response = await post([`/notes/books/${ids.book}`, { title: 'Renamed' }], 'application/json').expect(200);
    expect(response.body).toEqual({
      status: 'success', book: { id: ids.book, title: 'Renamed' }, refreshUrl: `/notes/books/${ids.book}`,
    });
  });

  it('answers an import that could not be asked for, or whose outcome is unknown, without a second try', async () => {
    const exported = await createBookExportService({
      reads: catalogueReadsOf(db).books, managedMediaService: app.locals.managedMediaService, tempRoot: tmpDir,
    }).createExport([ids.book]);
    const archive = fs.readFileSync(exported.filePath);
    exported.cleanup();
    const importing = () => agent.post('/notes/books/import').timeout(ANSWER_MS).set('Accept', 'application/json')
      .field('_csrf', csrfToken).attach('archive', archive, 'books.zip');
    const titles = () => shelf.listBooks().map((book) => book.title);

    faults.submissions = true;
    const refused = await importing();
    expect(refused.status).toBe(503);
    expect(refused.text).not.toContain('internal detail');
    expect(titles()).toEqual(['Atlas', 'Birds']);

    faults = { reads: [], outcomes: true };
    const unknown = await importing();
    expect(unknown.status).toBe(500);
    expect(unknown.text).not.toMatch(/internal detail|Nothing was changed/);
    expect(titles()).toEqual(['Atlas', 'Birds', 'Atlas-1']);
    expect(db.prepare("SELECT COUNT(*) FROM application_logs WHERE event = 'book.imported'").pluck().get()).toBe(0);
  });
});
