/**
 * What the Page routes answer when CreatorCrate Core cannot be asked about the
 * Pages, or cannot tell what a change of them did: an answer always, a change
 * that was made never told as failed, and one of unknown outcome never told as
 * not made.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp, pagesOf, shelfOf } from './helpers/app.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { isCatalogueRequest } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { createNoteDeletionId } from '../src/services/note-service.js';

// A request left unanswered must fail its test long before the runner does.
const ANSWER_MS = 10_000;

describe('Pages without an answer of Core', () => {
  let tmpDir;
  let db;
  let pages;
  let agent;
  let csrfToken;
  let ids;
  // `reads` of Pages fail; `submissions` are refused; `outcomes` are given as
  // unknown; `readsAfterChange` has reads fail once a change was made.
  let faults;
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(reason); };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-pages-rejection-'));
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
      if (faults.reads && type === 'catalogue_notes' && isCatalogueRequest(type)) throw refused();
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
    const shelf = shelfOf(app);
    pages = pagesOf(app);
    const project = Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, project_type)
      VALUES ('Host', 'host', '', '', 'tbd', 'images')`).run().lastInsertRowid);
    const book = shelf.createBook({ title: 'Atlas' }).id;
    const chapter = shelf.createChapter({ bookId: book, title: 'North' }).id;
    const [note, other] = ['Page', 'Other'].map((title) => pages.createNote({ chapterId: chapter, title, content: 'text', projectIds: [project] }).id);
    pages.updateNote(note, { title: 'Newer' });
    ids = { project, book, chapter, note, other, revision: pages.listNoteRevisions(note)[0].id };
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
  const stored = () => JSON.stringify(['notes', 'note_revisions', 'book_contents', 'project_related_note_order', 'note_deletion_snapshots']
    .map((table) => db.prepare(`SELECT * FROM ${table}`).all()));

  it('answers every page that shows Pages with the failed read', async () => {
    const urls = [
      `/notes/chapters/${ids.chapter}`, `/notes/chapters/${ids.chapter}/notes/order`,
      `/notes/${ids.note}`, `/notes/${ids.note}/edit`, `/notes/${ids.note}/revisions/${ids.revision}`,
    ];
    for (const url of urls) await agent.get(url).timeout(ANSWER_MS).expect(200);
    faults.reads = true;
    for (const url of urls) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      expect([url, response.status]).toEqual([url, 503]);
      expect(response.text).not.toContain('internal detail');
    }
    for (const url of [`/notes/projects/${ids.project}/order`, `/notes/page-deletions?chapterId=${ids.chapter}`, `/notes/page-deletions/${createNoteDeletionId()}`]) {
      const response = await agent.get(url).set('Accept', 'application/json').timeout(ANSWER_MS);
      expect([url, response.status >= 500]).toEqual([url, true]);
      expect(response.text).not.toContain('internal detail');
    }
  });

  const place = (...of) => [{ type: 'chapter', id: ids.chapter, pages: of }];
  const CHANGES = [
    { name: 'a save', request: () => [`/notes/${ids.note}`, { title: 'Saved', content: 'saved' }], done: () => pages.findById(ids.note).title === 'Saved' },
    { name: 'a move', request: () => [`/notes/${ids.note}/move`, { targetContainer: `book:${ids.book}` }], done: () => pages.findById(ids.note).chapter_id === null },
    { name: 'a deletion', request: () => [`/notes/${ids.note}/delete`, { deletionId: createNoteDeletionId() }], done: () => !pages.findById(ids.note) },
    {
      name: 'the restoration of a revision', request: () => [`/notes/${ids.note}/revisions/${ids.revision}/restore`],
      done: () => pages.findById(ids.note).title === 'Page', formOnly: true,
    },
    {
      name: 'the order of a Chapter', request: () => [`/notes/chapters/${ids.chapter}/notes/reorder`, { orderedNoteIds: `${ids.other},${ids.note}` }],
      done: () => pages.listNotesForChapter(ids.chapter)[0].id === ids.other,
    },
    {
      name: 'the order of a whole Book',
      request: () => [`/notes/books/${ids.book}/hierarchy/reorder`, {
        hierarchy: JSON.stringify({ version: 1, expected: place(ids.note, ids.other), target: place(ids.other, ids.note) }),
      }],
      done: () => pages.listNotesForChapter(ids.chapter)[0].id === ids.other,
      // Its dialog has words of its own for any failure.
      unworded: true,
    },
    {
      name: 'the order of related notes',
      request: () => [`/notes/projects/${ids.project}/order`, { expectedNoteIds: [ids.note, ids.other], orderedNoteIds: [ids.other, ids.note] }],
      done: () => pages.relatedOrder(ids.project)[0] === ids.other, jsonOnly: true,
    },
  ];

  describe.each(CHANGES)('$name', ({ request, done, formOnly, jsonOnly, unworded }) => {
    const accepts = [...(jsonOnly ? [] : ['text/html']), ...(formOnly ? [] : ['application/json'])];

    it('is told as not made while Core cannot be asked', async () => {
      const before = stored();
      faults.submissions = true;
      for (const accept of accepts) {
        const answered = await post(request(), accept);
        expect(answered.status).toBeGreaterThanOrEqual(500);
        if (accept === 'application/json' && !unworded) expect(answered.body.message).toMatch(/No changes were made|Nothing was changed/);
        expect(answered.text).not.toContain('internal detail');
      }
      expect(stored()).toBe(before);
    });

    it.each(accepts)('is never told as failed when Core cannot tell (%s)', async (accept) => {
      faults.outcomes = true;
      const answered = await post(request(), accept);
      expect(answered.status).toBe(500);
      expect(answered.text).not.toMatch(/No changes were made|Nothing was changed|internal detail/);
      expect(done()).toBe(true);
    });

    it.each(accepts)('is told as made although nothing can be read afterwards (%s)', async (accept) => {
      faults.readsAfterChange = true;
      const answered = await post(request(), accept);
      expect(answered.status).toBe(accept === 'text/html' ? 302 : 200);
      expect(done()).toBe(true);
    });
  });
});
