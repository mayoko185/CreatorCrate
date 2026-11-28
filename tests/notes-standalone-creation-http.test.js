// WP04A-4 — the standalone Notes forms (GET /notes/new, GET /notes/:id/edit and
// their native re-renders) over the real application: authentication, CSRF,
// the production Notes creation adapters, real routes and a disposable SQLite
// database, inspected directly. Covers the standalone New Page's own native
// creation identity (WP04A-F1: no ticket on an ordinary visit; the ticket a
// deliberate native preparation issues, exclusively), every native outcome's
// re-render and ticket policy, the native fence beside an admitted unresolved
// submission, verification-only resume from the Submissions page, and the
// native Edit Page's preservation of an unchanged stored body.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { NOTE_PAGE_CREATE_OPERATION as PAGE } from '../src/services/note-creation-operations.js';
import request from 'supertest';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '4'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const EVIDENCE_DIR = process.env.NOTES_WP04A4_EVIDENCE_DIR || null;

function recordEvidence(name, data) {
  if (!EVIDENCE_DIR) return;
  fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
  fs.writeFileSync(path.join(EVIDENCE_DIR, `${name}.json`), `${JSON.stringify(data, null, 2)}\n`);
}

const ticketOf = (html) => html.match(/name="_creationOperation" value="([^"]+)" data-native-creation-ticket="([a-z]+)"/);
const textareaOf = (html) => html.match(/<textarea id="content"[^>]*>([\s\S]*?)<\/textarea>/)?.[1] ?? null;
const formTag = (html) => html.match(/<form id="note-form"[^>]*>/)?.[0] ?? '';
const unescape = (text) => text.replace(/&#39;/g, "'").replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');

describe('WP04A-4 standalone Notes forms (native creation identity and source preservation)', () => {
  let tmpDir;
  let db;
  let clock;
  let app;
  let agent;
  let csrf;
  let book;
  let chapter;
  let projectId;
  let assetId;

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const opsFor = (scope) => db.prepare('SELECT * FROM creation_operations WHERE target_scope = ? ORDER BY issued_at, operation_id').all(scope);
  const noteBytes = (id) => db.prepare('SELECT hex(content) AS hex, content FROM notes WHERE id = ?').get(id);
  const identityOf = (noteId) => db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(noteId)?.operation_id ?? null;
  const activityCount = () => count('application_logs', "event = 'note.created'");
  const revisionCount = (noteId) => count('note_revisions', 'note_id = ?', noteId);
  const injectFailure = () => db.exec("CREATE TEMP TRIGGER wp04a4_rollback BEFORE INSERT ON note_projects BEGIN SELECT RAISE(ABORT, 'WP04A-4 injected failure'); END");
  const removeFailure = () => db.exec('DROP TRIGGER temp.wp04a4_rollback');
  async function standaloneForm(query) {
    const response = await agent.get('/notes/new').query(query).expect(200);
    return { response, html: response.text, ticket: ticketOf(response.text)?.[1] ?? null, mode: ticketOf(response.text)?.[2] ?? null };
  }
  // WP04A-F1: a native Create on the unprepared form (its `formaction`).
  const parentOf = (query) => (query.chapterId !== undefined ? { chapterId: String(query.chapterId) } : { bookId: String(query.bookId) });
  async function preparedForm(query, values = {}, { as = agent, token = csrf, status = 200 } = {}) {
    const response = await as.post('/notes/new/prepare').type('form')
      .send({ _csrf: token, ...parentOf(query), title: '', content: '', ...values }).expect(status);
    return { response, html: response.text, ticket: ticketOf(response.text)?.[1] ?? null, mode: ticketOf(response.text)?.[2] ?? null };
  }

  const nativePost = (body, { ticket = null } = {}) => agent.post('/notes').type('form')
    .send({ _csrf: csrf, ...(ticket ? { _creationOperation: ticket } : {}), ...body });

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04a4-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    clock = T0;
    app = createApp({
      appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, { appDataRoot, authState: { csrfPepper: PEPPER }, authConfig: AUTH_CONFIG, creationOperationNow: () => clock });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    book = app.locals.bookService.createBook({ title: 'Standalone Book' });
    chapter = app.locals.chapterService.createChapter({ bookId: book.id, title: 'Standalone Chapter' });
    projectId = Number(db.prepare(
      `INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
       VALUES ('Linked Project', 'linked-project', '', '', 'tbd', NULL, 'images')`,
    ).run().lastInsertRowid);
    assetId = db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at)
      VALUES (?, 'linked.png', 'linked.png', 'png', 'image/png', 1, 1, datetime('now'))
      RETURNING id
    `).get(projectId).id;
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('A — the standalone form carries its own operation identity', () => {
    it.each([['book', () => ({ bookId: book.id }), () => `book:${book.id}`], ['chapter', () => ({ chapterId: chapter.id }), () => `chapter:${chapter.id}`]])(
      '%s: an ordinary visit issues nothing; a native preparation issues one exclusive ticket for exactly its parent',
      async (_kind, query, scope) => {
        const { response, html, ticket } = await standaloneForm(query());
        expect(response.headers['cache-control']).toBe('no-store');
        // WP04A-F1: no ticket, nothing in the ledger; Create prepares first.
        expect(ticket).toBeNull();
        expect(html).not.toContain('name="_creationOperation"');
        expect(html).toMatch(/formaction="\/notes\/new\/prepare" data-native-creation-prepare/);
        expect(html).toContain('data-native-creation-unprepared');
        expect(opsFor(scope())).toHaveLength(0);
        const tag = formTag(html);
        expect(tag).toContain('data-dialog-async="true"');
        expect(tag).toMatch(/\sdata-notes-standalone[\s>]/);
        expect(tag).toContain('data-notes-editor-engine="codemirror"');
        expect(tag).toMatch(/\sdata-notes-editor-new-content[\s>]/);
        expect(tag).toContain(`data-creation-scope="${scope()}"`);
        expect(tag).toContain(`data-creation-session="notes:${scope()}"`);
        // Repeated ordinary visits (refresh, Back, more tabs) still issue nothing.
        await standaloneForm(query());
        expect(opsFor(scope())).toHaveLength(0);

        const draft = { title: '  Kept  ', content: '\r\nLine\r\n', projectIds: [String(projectId)] };
        const prepared = await preparedForm(query(), draft);
        expect(prepared.response.headers['cache-control']).toBe('no-store');
        expect(prepared.ticket).toMatch(/^cco1\./);
        expect(prepared.mode).toBe('fresh');
        expect(prepared.html.match(/name="_creationOperation"/g)).toHaveLength(1);
        expect(prepared.html).not.toContain('formaction=');
        expect(prepared.html).toContain('This form is ready to create the Page.');
        expect(prepared.html).toContain('value="  Kept  "');
        expect(textareaOf(prepared.html)).toBe('\n\r\nLine\r\n');
        expect(prepared.html).toMatch(new RegExp(`name="projectIds\\[\\]"[^>]*value="${projectId}"[^>]*checked`));
        const ops = opsFor(scope());
        expect(ops).toHaveLength(1);
        expect(ops[0]).toMatchObject({ operation_type: PAGE, state: 'issued', payload_fingerprint: null });
        expect(count('notes')).toBe(0);

        // A second preparation beside that deliverable unused ticket is fenced.
        const second = await preparedForm(query(), { title: 'Second' });
        expect(second.ticket).toBeNull();
        expect(second.html).toContain('An earlier New Page submission here is not resolved yet');
        expect(second.html).toContain('data-native-creation-recovery');
        expect(second.html).toMatch(/formaction="\/notes\/new\/prepare"/);
        expect(second.html).toContain('value="Second"');
        expect(opsFor(scope())).toHaveLength(1);
      },
    );

    it('preparation never creates and refuses an invalid or missing parent', async () => {
      await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, title: 'x' }).expect(404);
      await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: String(book.id), chapterId: String(chapter.id) }).expect(404);
      await agent.post('/notes/new/prepare').type('form').send({ _csrf: csrf, bookId: '999999' }).expect(404);
      await agent.post('/notes/new/prepare').type('form').send({ bookId: String(book.id) }).expect(403);
      expect(count('creation_operations')).toBe(0);
      expect(count('notes')).toBe(0);
    });

    it('a resume id that is not text is not a form', async () => {
      await agent.get('/notes/new').query({ bookId: book.id, resumeOperation: ['a', 'b'] }).expect(404);
    });
  });

  // Without authentication the owner is the browser's visitor cookie. On its
  // very first request that cookie is minted in the same response, and the
  // render's CSRF token and creation key both belong to it.
  it('A — a first visit without authentication can prepare a usable key for that visitor', async () => {
    const visitorApp = createApp({
      appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, { appDataRoot: path.join(tmpDir, 'app'), authState: { csrfPepper: PEPPER }, creationOperationNow: () => clock });
    const visitor = request.agent(visitorApp);
    const first = await visitor.get('/notes/new').query({ bookId: book.id }).expect(200);
    expect(first.headers['set-cookie'].some((cookie) => cookie.startsWith('cc_csrf_anon='))).toBe(true);
    const token = first.text.match(/name="_csrf" value="([^"]+)"/)[1];
    const ticket = (await preparedForm({ bookId: book.id }, {}, { as: visitor, token })).ticket;
    expect(ticket).toMatch(/^cco1\./);
    const created = await visitor.post('/notes').type('form')
      .send({ _csrf: token, _creationOperation: ticket, bookId: String(book.id), title: 'Visitor', content: 'v' }).expect(303);
    expect(identityOf(Number(created.headers.location.split('/').pop()))).toBeTruthy();
    // Another visitor cannot use it.
    const other = request.agent(visitorApp);
    const otherPage = await other.get('/notes/new').query({ bookId: book.id }).expect(200);
    const otherToken = otherPage.text.match(/name="_csrf" value="([^"]+)"/)[1];
    await other.post('/notes').type('form')
      .send({ _csrf: otherToken, _creationOperation: ticket, bookId: String(book.id), title: 'Visitor', content: 'v' }).expect(404);
    expect(count('notes', "title = 'Visitor'")).toBe(1);
  });

  describe('B — native creation, exact received bytes, replay', () => {
    it('creates exactly one Page with the bytes received, its identity, connections and activity; a resubmission replays', async () => {
      const { ticket } = await preparedForm({ chapterId: chapter.id });
      // What a browser's own form encoding sends for a textarea: CR LF.
      const content = '\r\n\r\n# Título 🌸\r\n\ttab\r\ntrailing  \r\n```js\r\n    indented();\r\n```\r\n<div>raw &amp; literal</div>\r\n\r\n';
      const body = { chapterId: String(chapter.id), title: 'Native Page', content, projectIds: [String(projectId)], assetIds: [String(assetId)] };
      const first = await nativePost(body, { ticket }).expect(303);
      const noteId = Number(first.headers.location.split('/').pop());
      expect(first.headers.location).toBe(`/notes/${noteId}`);
      expect(noteBytes(noteId).content).toBe(content);
      expect(noteBytes(noteId).hex).toBe(Buffer.from(content, 'utf8').toString('hex').toUpperCase());
      const operationId = identityOf(noteId);
      const op = opRow(operationId);
      expect(op).toMatchObject({ state: 'committed', target_scope: `chapter:${chapter.id}`, operation_type: PAGE });
      expect(op.payload_fingerprint).toMatch(/^[0-9a-f]{64}$/);
      expect(db.prepare('SELECT project_id FROM note_projects WHERE note_id = ?').all(noteId)).toEqual([{ project_id: projectId }]);
      expect(db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ?').all(noteId)).toEqual([{ asset_id: assetId }]);
      expect(count('notes')).toBe(1);
      expect(revisionCount(noteId)).toBe(0);
      expect(activityCount()).toBe(1);

      // Refresh/Back resubmission of the same form: the same Page, nothing new.
      const replay = await nativePost(body, { ticket }).expect(303);
      expect(replay.headers.location).toBe(`/notes/${noteId}`);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(count('notes')).toBe(1);
      expect(activityCount()).toBe(1);
      expect(opRow(operationId).payload_fingerprint).toBe(op.payload_fingerprint);
      recordEvidence('native-exact-create', { noteId, operationId, hex: noteBytes(noteId).hex, fingerprint: op.payload_fingerprint });
    });

    it('a Book-root native Page joins Book contents in order; an explicitly empty body is kept empty', async () => {
      const { ticket } = await preparedForm({ bookId: book.id });
      const created = await nativePost({ bookId: String(book.id), title: 'Root', content: '' }, { ticket }).expect(303);
      const noteId = Number(created.headers.location.split('/').pop());
      expect(noteBytes(noteId).content).toBe('');
      const contents = db.prepare('SELECT item_type, item_id FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(book.id);
      expect(contents.at(-1)).toEqual({ item_type: 'page', item_id: noteId });
      expect(contents.filter((row) => row.item_type === 'chapter')).toHaveLength(1);
    });

    it('a ticket for another parent, or a missing one, creates nothing and mints nothing', async () => {
      const { ticket } = await preparedForm({ bookId: book.id });
      const before = count('creation_operations');
      const wrong = await nativePost({ chapterId: String(chapter.id), title: 'Wrong', content: 'x' }, { ticket }).expect(400);
      expect(wrong.text).toContain('>x</textarea>');
      expect(wrong.text).not.toContain('name="_creationOperation"');
      expect(wrong.text).toContain('data-native-creation-recovery');
      const missing = await nativePost({ chapterId: String(chapter.id), title: 'Unkeyed', content: 'y' }).expect(428);
      expect(missing.text).toContain('>y</textarea>');
      expect(missing.text).not.toContain('name="_creationOperation"');
      expect(count('notes')).toBe(0);
      expect(count('creation_operations')).toBe(before);
      expect(opRow(opsFor(`book:${book.id}`)[0].operation_id).state).toBe('issued');
    });
  });

  describe('C — native validation and corrected submission', () => {
    it('a refused draft is shown again with its messages and a fresh key; the correction creates once', async () => {
      const { ticket } = await preparedForm({ chapterId: chapter.id });
      const draft = { chapterId: String(chapter.id), title: '   ', content: '\r\n\r\nKeep  me\r\n', projectIds: [String(projectId)] };
      const refused = await nativePost(draft, { ticket }).expect(422);
      const [, freshTicket, mode] = ticketOf(refused.text);
      expect(mode).toBe('fresh');
      expect(freshTicket).not.toBe(ticket);
      expect(refused.text).toContain('Title is required.');
      expect(refused.text).toContain('value="   "');
      // The leading blank lines survive the textarea's parser (one extra newline).
      expect(textareaOf(refused.text)).toBe('\n\r\n\r\nKeep  me\r\n');
      expect(refused.text).toMatch(new RegExp(`name="projectIds\\[\\]"[^>]*value="${projectId}"[^>]*checked`));
      expect(formTag(refused.text)).toContain('data-notes-editor-engine="codemirror"');
      expect(refused.text).toMatch(/<dialog id="note-create-dialog"[^>]*\sopen/);
      const ops = opsFor(`chapter:${chapter.id}`);
      expect(ops.map((row) => row.state).sort()).toEqual(['issued', 'rejected']);
      const first = ops.find((row) => row.state === 'rejected');

      // Replaying the refused ticket stays refused; it can never create.
      await nativePost({ ...draft, title: 'Corrected' }, { ticket }).expect(409);
      expect(count('notes')).toBe(0);

      const created = await nativePost({ ...draft, title: 'Corrected' }, { ticket: freshTicket }).expect(303);
      const noteId = Number(created.headers.location.split('/').pop());
      expect(noteBytes(noteId).content).toBe('\r\n\r\nKeep  me\r\n');
      expect(count('notes')).toBe(1);
      expect(identityOf(noteId)).not.toBe(first.operation_id);
    });

    it('malformed input keeps its unused key for the corrected submission', async () => {
      const { ticket } = await preparedForm({ bookId: book.id });
      const malformed = await agent.post('/notes').type('form')
        .send(`_csrf=${encodeURIComponent(csrf)}&_creationOperation=${encodeURIComponent(ticket)}&bookId=${book.id}&title=a&title=b&content=x`)
        .expect(400);
      const [, kept, mode] = ticketOf(malformed.text);
      expect(kept).toBe(ticket);
      expect(mode).toBe('retained');
      expect(opsFor(`book:${book.id}`)[0].state).toBe('issued');
      await nativePost({ bookId: String(book.id), title: 'Fixed', content: 'x' }, { ticket: kept }).expect(303);
      expect(count('notes')).toBe(1);
    });

    it('an accepted execution rolled back keeps the original; the unchanged retry completes it once', async () => {
      const { ticket } = await preparedForm({ bookId: book.id });
      const body = { bookId: String(book.id), title: 'Rolled back', content: 'Body', projectIds: [String(projectId)] };
      injectFailure();
      let failed;
      try {
        failed = await nativePost(body, { ticket }).expect(500);
      } finally {
        removeFailure();
      }
      const [, kept, mode] = ticketOf(failed.text);
      expect(kept).toBe(ticket);
      expect(mode).toBe('retained');
      expect(failed.text).toContain('Create again to retry the same submission.');
      expect(failed.text).not.toMatch(/injected|SQLITE/);
      const op = opsFor(`book:${book.id}`)[0];
      expect(op.state).toBe('accepted');
      expect(count('notes')).toBe(0);

      // Different values under the bound original are refused, nothing created.
      const mismatch = await nativePost({ ...body, title: 'Changed' }, { ticket: kept }).expect(409);
      expect(ticketOf(mismatch.text)[1]).toBe(ticket);
      expect(count('notes')).toBe(0);

      const retried = await nativePost(body, { ticket: kept }).expect(303);
      const noteId = Number(retried.headers.location.split('/').pop());
      expect(identityOf(noteId)).toBe(op.operation_id);
      expect(opRow(op.operation_id).payload_fingerprint).toBe(op.payload_fingerprint);
      expect(count('notes')).toBe(1);
      expect(activityCount()).toBe(1);
    });

    it('a cancelled form or an expired unused one creates nothing and offers a fresh key', async () => {
      const { ticket } = await preparedForm({ bookId: book.id });
      await agent.post('/creation-operations/close').set('X-CSRF-Token', csrf).set('Idempotency-Key', ticket).send({}).expect(200);
      const closed = await nativePost({ bookId: String(book.id), title: 'After close', content: 'c' }, { ticket }).expect(409);
      expect(closed.text).toContain('That submission was cancelled');
      expect(ticketOf(closed.text)[2]).toBe('fresh');
      expect(ticketOf(closed.text)[1]).not.toBe(ticket);

      // WP04A-F1: that fresh key is the one deliverable form now; another
      // preparation beside it is fenced. It expires unused.
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      const later = { ticket: ticketOf(closed.text)[1] };
      clock += 8 * DAY;
      const expired = await nativePost({ bookId: String(book.id), title: 'Expired', content: 'e' }, { ticket: later.ticket }).expect(410);
      expect(expired.text).toContain('This form expired before it was sent');
      expect(ticketOf(expired.text)[2]).toBe('fresh');
      expect(count('notes')).toBe(0);
    });
  });

  describe('D — native fence, recovery and verification-only resume', () => {
    async function admittedUnresolved(body) {
      const { ticket } = await preparedForm({ bookId: book.id });
      injectFailure();
      try {
        // The injected failure fires on the Project connection.
        await nativePost({ projectIds: [String(projectId)], ...body }, { ticket }).expect(500);
      } finally {
        removeFailure();
      }
      return opsFor(`book:${book.id}`).find((row) => row.state === 'accepted');
    }

    it('no fresh key beside an admitted unresolved submission; the Submissions page resumes it for verification', async () => {
      const body = { bookId: String(book.id), title: 'Lost answer', content: 'Original\r\nbody', projectIds: [String(projectId)] };
      const op = await admittedUnresolved(body);
      const fenced = await preparedForm({ bookId: book.id });
      expect(fenced.ticket).toBeNull();
      expect(fenced.html).toContain('An earlier New Page submission here is not resolved yet');
      const recoveryLink = unescape(fenced.html.match(/href="([^"]+)" data-native-creation-recovery/)[1]);
      expect(recoveryLink).toBe(`/creation-operations/recovery?operationType=${encodeURIComponent(PAGE)}&scope=${encodeURIComponent(`book:${book.id}`)}`);
      const issuedBefore = count('creation_operations');

      const recovery = await agent.get(recoveryLink).expect(200);
      const resume = unescape(recovery.text.match(/href="(\/notes\/new\?[^"]+)"/)[1]);
      expect(resume).toBe(`/notes/new?bookId=${book.id}&resumeOperation=${op.operation_id}`);

      const resumed = await agent.get(resume).expect(200);
      const [, verifyTicket, mode] = ticketOf(resumed.text);
      expect(verifyTicket).toMatch(/^ccr1\./);
      expect(mode).toBe('verify');
      expect(resumed.text).toContain('>Verify and create</button>');
      expect(resumed.text).toContain('Re-enter the original submission.');
      expect(count('creation_operations')).toBe(issuedBefore);

      // Re-entered values that differ are refused; nothing is bound or created.
      const wrong = await nativePost({ ...body, content: 'Original\r\nbody changed' }, { ticket: verifyTicket }).expect(409);
      expect(ticketOf(wrong.text)[1]).toBe(verifyTicket);
      expect(ticketOf(wrong.text)[2]).toBe('verify');
      expect(count('notes')).toBe(0);

      const verified = await nativePost(body, { ticket: verifyTicket }).expect(303);
      const noteId = Number(verified.headers.location.split('/').pop());
      expect(identityOf(noteId)).toBe(op.operation_id);
      expect(noteBytes(noteId).content).toBe('Original\r\nbody');
      expect(count('notes')).toBe(1);
      expect(count('creation_operations')).toBe(issuedBefore);
      // Resolved: the form issues fresh keys again.
      expect((await preparedForm({ bookId: book.id })).mode).toBe('fresh');
      recordEvidence('native-verify-resume', { operationId: op.operation_id, noteId, hex: noteBytes(noteId).hex });
    });

    it('an unused earlier form cannot be resumed and fences (WP04A-F1); Close is authoritative and lifts it', async () => {
      const earlier = await preparedForm({ bookId: book.id });
      const earlierId = opsFor(`book:${book.id}`)[0].operation_id;
      const refused = await agent.get('/notes/new').query({ bookId: book.id, resumeOperation: earlierId }).expect(200);
      expect(ticketOf(refused.text)).toBeNull();
      expect(refused.text).toContain('The original submission may still complete.');
      // Its original may still be travelling: no replacement form.
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      expect(opsFor(`book:${book.id}`)).toHaveLength(1);
      // Native Close by id, then the earlier ticket can never run.
      await agent.post('/creation-operations/recovery/close').type('form')
        .send({ _csrf: csrf, operationType: PAGE, scope: `book:${book.id}`, operationId: earlierId }).expect(303);
      expect(opRow(earlierId).state).toBe('closed');
      const late = await nativePost({ bookId: String(book.id), title: 'Late', content: 'l' }, { ticket: earlier.ticket }).expect(409);
      expect(count('notes')).toBe(0);
      // Closed: the corrected form is a new intentional creation with its own key.
      expect(ticketOf(late.text)[2]).toBe('fresh');
      expect(opsFor(`book:${book.id}`).map((row) => row.state).sort()).toEqual(['closed', 'issued']);
    });

    it('a Closed admitted submission lifts the fence, and a new intentional creation follows', async () => {
      const op = await admittedUnresolved({ bookId: String(book.id), title: 'Cancel me', content: 'c' });
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      await agent.post('/creation-operations/recovery/close').type('form')
        .send({ _csrf: csrf, operationType: PAGE, scope: `book:${book.id}`, operationId: op.operation_id }).expect(303);
      expect(opRow(op.operation_id).state).toBe('closed');
      const fresh = await preparedForm({ bookId: book.id });
      expect(fresh.mode).toBe('fresh');
      await nativePost({ bookId: String(book.id), title: 'Intentional', content: 'c' }, { ticket: fresh.ticket }).expect(303);
      expect(count('notes')).toBe(1);
    });

    it('the fence is per parent: another Chapter of the same Book still issues', async () => {
      await admittedUnresolved({ bookId: String(book.id), title: 'Fenced', content: 'f' });
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      expect((await preparedForm({ chapterId: chapter.id })).mode).toBe('fresh');
    });
  });

  // WP04A-F1 (A4-F1): an issued row is no proof that its form was never sent.
  // The reviewer's held-original sequence at the HTTP boundary: K1 prepared
  // and "in flight" (not yet delivered), a second ordinary preparation, then
  // K1 arrives.
  describe('F — WP04A-F1 native preparation never issues beside a possibly in-flight original', () => {
    const graph = (scope) => ({
      notes: db.prepare('SELECT id, book_id, chapter_id, title, hex(content) AS hex FROM notes ORDER BY id').all(),
      receipts: opsFor(scope).map((row) => ({ operation_id: row.operation_id, state: row.state, fingerprint: row.payload_fingerprint })),
      links: db.prepare('SELECT note_id, operation_id FROM note_creation_operations ORDER BY note_id').all(),
    });

    it.each([['Book', () => ({ bookId: book.id }), () => `book:${book.id}`], ['Chapter', () => ({ chapterId: chapter.id }), () => `chapter:${chapter.id}`]])(
      '%s: held original A, a reopened form gets no K2 and cannot create B; releasing A creates exactly A',
      async (kind, query, scope) => {
        const k1 = await preparedForm(query(), { title: 'Held A' });
        const original = { ...parentOf(query()), title: 'Held A', content: 'First\r\nversion', projectIds: [String(projectId)], assetIds: [String(assetId)] };
        // Reopen New Page for the same parent while A is held.
        const reopened = await standaloneForm(query());
        expect(reopened.ticket).toBeNull();
        const second = await preparedForm(query(), { title: 'Retry draft B', content: 'Second version' });
        expect(second.ticket).toBeNull();
        expect(second.html).toContain('data-native-creation-recovery');
        expect(second.html).toContain('>Second version</textarea>');
        // Ordinary Create of B has no key to send: nothing is admitted.
        await nativePost({ ...parentOf(query()), title: 'Retry draft B', content: 'Second version' }).expect(428);
        const before = graph(scope());
        expect(before.notes).toHaveLength(0);
        expect(before.receipts).toEqual([{ operation_id: opsFor(scope())[0].operation_id, state: 'issued', fingerprint: null }]);
        // The Submissions page is the continuation.
        const recovery = await agent.get(unescape(second.html.match(/href="([^"]+)" data-native-creation-recovery/)[1])).expect(200);
        expect(recovery.text).toContain('data-creation-recovery-close');

        // Release A.
        const released = await nativePost(original, { ticket: k1.ticket }).expect(303);
        const noteId = Number(released.headers.location.split('/').pop());
        const after = graph(scope());
        expect(after.notes).toHaveLength(1);
        expect(after.notes[0]).toMatchObject({
          id: noteId, title: 'Held A', hex: Buffer.from('First\r\nversion').toString('hex').toUpperCase(),
          ...(kind === 'Chapter' ? { chapter_id: chapter.id } : { book_id: book.id, chapter_id: null }),
        });
        expect(after.receipts).toHaveLength(1);
        expect(after.receipts[0].state).toBe('committed');
        expect(after.links).toEqual([{ note_id: noteId, operation_id: after.receipts[0].operation_id }]);
        expect(db.prepare('SELECT project_id FROM note_projects WHERE note_id = ?').all(noteId)).toEqual([{ project_id: projectId }]);
        expect(db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ?').all(noteId)).toEqual([{ asset_id: assetId }]);
        expect(count('notes', "title = 'Retry draft B'")).toBe(0);
        expect(activityCount()).toBe(1);
        // Resolved: an intentional fresh creation is available again.
        expect((await preparedForm(query())).mode).toBe('fresh');
        recordEvidence(`wp04af1-held-original-${kind.toLowerCase()}`, { before, after });
      },
    );

    it('Close wins before the original arrives: the original is fenced, a fresh creation follows', async () => {
      const k1 = await preparedForm({ bookId: book.id });
      const id = opsFor(`book:${book.id}`)[0].operation_id;
      await agent.post('/creation-operations/recovery/close').type('form')
        .send({ _csrf: csrf, operationType: PAGE, scope: `book:${book.id}`, operationId: id }).expect(303);
      const late = await nativePost({ bookId: String(book.id), title: 'Late A', content: 'a' }, { ticket: k1.ticket }).expect(409);
      const fresh = ticketOf(late.text)[1];
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      await nativePost({ bookId: String(book.id), title: 'B', content: 'b' }, { ticket: fresh }).expect(303);
      expect(db.prepare('SELECT title FROM notes').all()).toEqual([{ title: 'B' }]);
      expect(opRow(id).state).toBe('closed');
    });

    it('the original wins before Close: Close reports committed, nothing else is created', async () => {
      const k1 = await preparedForm({ bookId: book.id });
      const id = opsFor(`book:${book.id}`)[0].operation_id;
      await nativePost({ bookId: String(book.id), title: 'A', content: 'a' }, { ticket: k1.ticket }).expect(303);
      const closed = await agent.post('/creation-operations/recovery/close').type('form')
        .send({ _csrf: csrf, operationType: PAGE, scope: `book:${book.id}`, operationId: id }).expect(303);
      expect(closed.headers.location).toContain('outcome=committed');
      expect(opRow(id).state).toBe('committed');
      expect(count('notes')).toBe(1);
    });

    it('several unresolved operations all fence until each is resolved', async () => {
      // WP04A-F3: enhanced issuance is fenced too (CREATION_UNRESOLVED), so
      // the second unresolved row is seeded below the orchestrator, as rows
      // from before this policy (or another browser's race lost at the
      // service) would be.
      const issued = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).set('Accept', 'application/json')
        .send({ operationType: PAGE, scope: `book:${book.id}` }).expect(201);
      const a = issued.body.creation.operationId;
      const refused = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).set('Accept', 'application/json')
        .send({ operationType: PAGE, scope: `book:${book.id}` }).expect(409);
      expect(refused.body).toMatchObject({ code: 'CREATION_UNRESOLVED', creation: { disposition: 'unresolved', counts: { accepted: 0, unused: 1 } } });
      expect(refused.body.creation.ticket).toBeUndefined();
      const owner = opRow(a).owner_key;
      const b = app.locals.creationOperationService.issue({ ownerKey: owner, operationType: PAGE, targetScope: `book:${book.id}` }).operationId;
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      const close = (operationId) => agent.post('/creation-operations/recovery/close').type('form')
        .send({ _csrf: csrf, operationType: PAGE, scope: `book:${book.id}`, operationId }).expect(303);
      await close(a);
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      await close(b);
      expect((await preparedForm({ bookId: book.id })).mode).toBe('fresh');
    });

    it('expiry: an unused ticket stops fencing at its deadline; an accepted one keeps fencing beyond it', async () => {
      await preparedForm({ bookId: book.id });
      clock += 7 * DAY - 1;
      expect((await preparedForm({ bookId: book.id })).ticket).toBeNull();
      clock += 1;
      expect((await preparedForm({ bookId: book.id })).mode).toBe('fresh');

      const k = await preparedForm({ chapterId: chapter.id });
      injectFailure();
      try {
        await nativePost({ chapterId: String(chapter.id), title: 'Accepted', content: 'x', projectIds: [String(projectId)] }, { ticket: k.ticket }).expect(500);
      } finally {
        removeFailure();
      }
      clock += 30 * DAY;
      expect(opsFor(`chapter:${chapter.id}`)[0].state).toBe('accepted');
      expect((await preparedForm({ chapterId: chapter.id })).ticket).toBeNull();
    });

    it('a refused draft with another unresolved form beside it gets no fresh key', async () => {
      const k1 = await preparedForm({ bookId: book.id });
      // WP04A-F3: the other unresolved form is seeded below the orchestrator
      // (exclusive issuance would refuse it beside K1).
      app.locals.creationOperationService.issue({ ownerKey: opsFor(`book:${book.id}`)[0].owner_key, operationType: PAGE, targetScope: `book:${book.id}` });
      const refused = await nativePost({ bookId: String(book.id), title: '   ', content: 'keep' }, { ticket: k1.ticket }).expect(422);
      expect(ticketOf(refused.text)).toBeNull();
      expect(refused.text).toContain('Title is required.');
      expect(refused.text).toContain('An earlier New Page submission here is not resolved yet');
      expect(refused.text).toContain('>keep</textarea>');
      expect(refused.text).toMatch(/formaction="\/notes\/new\/prepare"/);
    });

    it('a failed check never clears issuance, and concurrent preparations serialize on the writer lock', async () => {
      const orchestrator = app.locals.creationOperationOrchestrator;
      // The owner key from one real preparation, which is then closed.
      const first = await preparedForm({ bookId: book.id });
      const owner = opsFor(`book:${book.id}`)[0].owner_key;
      await agent.post('/creation-operations/close').set('X-CSRF-Token', csrf).set('Idempotency-Key', first.ticket).send({}).expect(200);
      const auth = { enabled: true, authenticated: true, username: AUTH_CONFIG.username };
      const issue = () => orchestrator.issueExclusive({ ownerKey: owner, operationType: PAGE, scope: `book:${book.id}`, context: { auth } });
      // Two preparations racing the same empty state: only one is issued.
      const results = [issue(), issue()];
      expect(results.map((r) => r.disposition).sort()).toEqual(['issued', 'unresolved']);
      // Another connection holding the writer lock: busy, nothing issued.
      const other = openDatabase(db.name);
      other.pragma('busy_timeout = 0');
      other.exec('BEGIN IMMEDIATE');
      const prevTimeout = db.pragma('busy_timeout', { simple: true });
      db.pragma('busy_timeout = 0');
      const opsBefore = count('creation_operations');
      try {
        expect(orchestrator.issueExclusive({ ownerKey: owner, operationType: PAGE, scope: `chapter:${chapter.id}`, context: { auth } }))
          .toMatchObject({ disposition: 'contention' });
      } finally {
        other.exec('ROLLBACK');
        closeDatabase(other);
        db.pragma(`busy_timeout = ${prevTimeout}`);
      }
      expect(count('creation_operations')).toBe(opsBefore);
    });
  });

  describe('E — native Edit Page keeps an unchanged stored body exactly', () => {
    const save = (id, body) => agent.post(`/notes/${id}`).type('form').send({ _csrf: csrf, ...body });

    it.each([
      ['legacy CR LF', 'one\r\ntwo\r\n'],
      ['lone CR', 'one\rtwo'],
      ['mixed endings', 'a\r\nb\nc\rd'],
      ['leading blank lines', '\r\n\nTop'],
      ['LF', 'plain\nlf\n'],
    ])('%s: an untouched native resubmission keeps the bytes and adds no revision', async (_label, stored) => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Stored', content: stored });
      const edit = await agent.get(`/notes/${note.id}/edit`).expect(200);
      // What the textarea holds once parsed, then what the browser sends.
      const parsed = textareaOf(edit.text).replace(/^\n/, '').replace(/\r\n?/g, '\n');
      const sent = parsed.replace(/\n/g, '\r\n');
      await save(note.id, { title: 'Renamed only', content: sent, projectIds: [String(projectId)] }).expect(302);
      const after = noteBytes(note.id);
      expect(after.content).toBe(stored);
      expect(db.prepare('SELECT title FROM notes WHERE id = ?').get(note.id).title).toBe('Renamed only');
      expect(db.prepare('SELECT project_id FROM note_projects WHERE note_id = ?').all(note.id)).toEqual([{ project_id: projectId }]);
      expect(revisionCount(note.id)).toBe(1);
      expect(db.prepare('SELECT content FROM note_revisions WHERE note_id = ?').get(note.id).content).toBe(stored);
    });

    it('an untouched resubmission with nothing else changed writes no revision', async () => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Same', content: 'x\r\ny' });
      await save(note.id, { title: 'Same', content: 'x\r\ny'.replace(/\r\n/g, '\r\n') }).expect(302);
      await save(note.id, { title: 'Same', content: 'x\ny' }).expect(302);
      expect(noteBytes(note.id).content).toBe('x\r\ny');
      expect(revisionCount(note.id)).toBe(0);
    });

    it('a genuinely changed native body is stored as received, an explicitly empty one included', async () => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Edit', content: 'old\nbody' });
      await save(note.id, { title: 'Edit', content: 'new\r\nbody' }).expect(302);
      expect(noteBytes(note.id).content).toBe('new\r\nbody');
      expect(revisionCount(note.id)).toBe(1);
      await save(note.id, { title: 'Edit', content: '' }).expect(302);
      expect(noteBytes(note.id).content).toBe('');
      expect(revisionCount(note.id)).toBe(2);
    });

    // WP04A-F2 (A4-F3): what a browser does with the rendered textarea. The
    // input stream turns CR LF and lone CR into LF, the parser drops one LF
    // straight after <textarea>, and the form encoding sends every LF as CR LF.
    const parsedBody = (html) => textareaOf(html).replace(/\r\n?/g, '\n').replace(/^\n/, '');
    const onWire = (value) => value.replace(/\n/g, '\r\n');
    const SEEDS = {
      LF: 'one\ntwo\n',
      CRLF: 'one\r\ntwo\r\n',
      'lone CR': 'one\rtwo',
      mixed: 'a\r\nb\nc\rd',
      'one leading blank line': '\nbody',
      'multiple leading blank lines': '\n\r\n\nbody',
      'newline only': '\n',
      'trailing blank lines': 'body\n\n\n',
      'tabs and trailing spaces': '\tindent  \n  x\t\n',
      empty: '',
    };
    const associations = (noteId) => db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(noteId);

    it.each(Object.entries(SEEDS))('A4-F3 %s: unchanged, title-only and Connections-only native Saves keep the exact bytes', async (_label, stored) => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Seed', content: stored, projectIds: [projectId] });
      const sent = onWire(parsedBody((await agent.get(`/notes/${note.id}/edit`).expect(200)).text));
      // A: entirely unchanged.
      await save(note.id, { title: 'Seed', content: sent, projectIds: [String(projectId)] }).expect(302);
      expect(noteBytes(note.id).content).toBe(stored);
      expect(revisionCount(note.id)).toBe(0);
      // B: title only.
      await save(note.id, { title: 'Seed renamed', content: sent, projectIds: [String(projectId)] }).expect(302);
      expect(noteBytes(note.id).content).toBe(stored);
      expect(revisionCount(note.id)).toBe(1);
      expect(db.prepare('SELECT content FROM note_revisions WHERE note_id = ?').get(note.id).content).toBe(stored);
      // C: Connections only (the Project removed).
      await save(note.id, { title: 'Seed renamed', content: sent }).expect(302);
      expect(noteBytes(note.id).content).toBe(stored);
      expect(associations(note.id)).toEqual([]);
      expect(db.prepare('SELECT id FROM notes WHERE id = ?').get(note.id)).toEqual({ id: note.id });
    });

    it.each([
      ['D: the sole leading blank line removed', '\nbody', (v) => v.slice(1), 'body'],
      ['D: the sole leading blank line of CR LF source removed', '\r\nbody', (v) => v.slice(1), 'body'],
      ['E: one of multiple leading blank lines removed', '\n\nbody', (v) => v.slice(1), '\r\nbody'],
      ['E: one of three mixed leading blank lines removed', '\n\r\n\nbody', (v) => v.slice(1), '\r\n\r\nbody'],
      ['F: a newline-only body replaced with explicit empty content', '\n', () => '', ''],
      ['F: a blank-lines-only body replaced with explicit empty content', '\r\n\r\n', () => '', ''],
      ['G: a leading blank line added', 'body', (v) => `\n${v}`, '\r\nbody'],
      ['G: a leading blank line added to a leading-blank body', '\nbody', (v) => `\n${v}`, '\r\n\r\nbody'],
      ['H: trailing blank lines removed', 'body\n\n\n', (v) => v.replace(/\n+$/, ''), 'body'],
      ['I: a genuine replacement', '\none\r\ntwo', () => 'replaced\nbody', 'replaced\r\nbody'],
    ])('A4-F3 %s is persisted as the native transport sends it', async (_label, stored, edit, expected) => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Edit', content: stored, projectIds: [projectId] });
      const parsed = parsedBody((await agent.get(`/notes/${note.id}/edit`).expect(200)).text);
      expect(parsed).toBe(stored.replace(/\r\n?/g, '\n'));
      await save(note.id, { title: 'Edit', content: onWire(edit(parsed)), projectIds: [String(projectId)] }).expect(302);
      const after = noteBytes(note.id);
      expect(after.content).toBe(expected);
      expect(after.content).not.toBe(stored);
      expect(revisionCount(note.id)).toBe(1);
      expect(db.prepare('SELECT content FROM note_revisions WHERE note_id = ?').get(note.id).content).toBe(stored);
      expect(associations(note.id)).toEqual([{ project_id: projectId }]);
      // The re-rendered form holds the edited body, every leading blank line included.
      expect(parsedBody((await agent.get(`/notes/${note.id}/edit`).expect(200)).text)).toBe(expected.replace(/\r\n?/g, '\n'));
    });

    it('A4-F3: an enhanced (JSON) Save that omits an unchanged body, or removes a leading line, is unchanged', async () => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Exact', content: '\r\n\nbody' });
      await agent.post(`/notes/${note.id}`).set('Accept', 'application/json').type('form')
        .send({ _csrf: csrf, title: 'Exact renamed' }).expect(200);
      expect(noteBytes(note.id).content).toBe('\r\n\nbody');
      await agent.post(`/notes/${note.id}`).set('Accept', 'application/json').type('form')
        .send({ _csrf: csrf, title: 'Exact renamed', content: '\nbody' }).expect(200);
      expect(noteBytes(note.id).content).toBe('\nbody');
      expect(revisionCount(note.id)).toBe(2);
    });

    it('an enhanced (JSON) save is exact: an LF replacement of a CR LF body is a change', async () => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Exact', content: 'a\r\nb' });
      await agent.post(`/notes/${note.id}`).set('Accept', 'application/json').type('form')
        .send({ _csrf: csrf, title: 'Exact', content: 'a\nb' }).expect(200);
      expect(noteBytes(note.id).content).toBe('a\nb');
      expect(revisionCount(note.id)).toBe(1);
    });

    it('the standalone Edit form and its validation render are the saving-in-place CodeMirror form', async () => {
      const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Form', content: '\nLead' });
      const edit = await agent.get(`/notes/${note.id}/edit`).expect(200);
      expect(formTag(edit.text)).toMatch(/data-dialog-async="true"[^>]*\sdata-notes-standalone[^>]*data-notes-editor-engine="codemirror"/);
      expect(formTag(edit.text)).not.toContain('data-creation-operation');
      expect(edit.text).not.toContain('name="_creationOperation"');
      expect(textareaOf(edit.text)).toBe('\n\nLead');
      const invalid = await save(note.id, { title: '', content: '\r\nLead changed' }).expect(422);
      expect(formTag(invalid.text)).toMatch(/data-notes-standalone[^>]*data-notes-editor-engine="codemirror"/);
      expect(textareaOf(invalid.text)).toBe('\n\r\nLead changed');
      expect(noteBytes(note.id).content).toBe('\nLead');
      expect(count('creation_operations')).toBe(0);
    });
  });
});
