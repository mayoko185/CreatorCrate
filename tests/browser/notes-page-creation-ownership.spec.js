// WP04A-F3 — New Page creation ownership across native and enhanced modes,
// over the production bundle and a real disposable SQLite database.
//
// A4-F1: ordinary enhanced issuance is the server's scoped check-and-issue,
// so a cached discovery clearance (or an issuance request already on its way)
// can never start K2 beside a native K1 that may still create.
// A4-F2: a replayed native document keeps its own operation association
// after takeover; a committed original is presented, never silently
// recreated, and a separate Page needs the explicit Create another.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:http';
import { createApp } from '../../src/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import { closeDatabase, openDatabase, runMigrations } from '../../src/db.js';

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04AF3_SHOTS
  ? path.resolve(process.env.NOTES_WP04AF3_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f3/screens/', import.meta.url));
const EVIDENCE = process.env.NOTES_WP04AF3_EVIDENCE
  ? path.resolve(process.env.NOTES_WP04AF3_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f3/sqlite/', import.meta.url));

const FIRST = 'Original A';
const BODY = 'Identical source and intent';
const M = {
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it',
  createdAssociated: 'This form was already submitted, and its Page was created.',
  deleted: 'The original submission created a record that has since been deleted.',
  discoveryUnavailable: 'CreatorCrate could not check for earlier submissions here',
};
const keyField = 'input[name="_creationOperation"]';
const create = (page) => page.getByRole('button', { name: 'Create', exact: true });

async function withStandalone(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04af3-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openDatabase(path.join(root, 'test.db'));
  let server;
  try {
    runMigrations(db, fileURLToPath(new URL('../../migrations', import.meta.url)));
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authState: { csrfPepper },
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
    });
    // A genuine native POST /notes can be held before admission.
    let gate = null;
    server = createServer((req, res) => {
      if (gate && req.method === 'POST' && req.url === '/notes') {
        const current = gate;
        gate = null;
        current.arrive();
        current.wait.then(() => app(req, res));
        return;
      }
      app(req, res);
    }).listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const { projectService, bookService, chapterService, noteService } = app.locals;
    const project = projectService.create({ title: 'Alpha Project', status: 'tbd' });
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    noteService.createNote({ chapterId: chapter.id, title: 'Existing Chapter Page' });
    noteService.createNote({ bookId: book.id, title: 'Existing Direct Page' });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const errors = [];
    const requests = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.origin !== origin) return;
      requests.push({ method: request.method(), path: url.pathname });
    });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    const createDialog = page.locator('#note-create-dialog');
    const panel = () => createDialog.locator('[data-creation-recovery]');
    const VIEW = "document.querySelector('#note-create-dialog #content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view";
    const t = {
      holdNextNativePost() {
        let release;
        let arrive;
        const arrived = new Promise((resolve) => { arrive = resolve; });
        const wait = new Promise((resolve) => { release = resolve; });
        gate = { arrive, wait };
        return { arrived, release };
      },
      app, db, origin, page, project, book, chapter, noteService, requests, errors, createDialog, panel,
      action: (name) => panel().getByRole('button', { name, exact: true }),
      link: (name) => panel().getByRole('link', { name, exact: true }),
      newPath: (host) => (host === 'Chapter' ? `/notes/new?chapterId=${chapter.id}` : `/notes/new?bookId=${book.id}`),
      scope: (host) => (host === 'Chapter' ? `chapter:${chapter.id}` : `book:${book.id}`),
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === '/notes'),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      closes: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations/close'),
      recovers: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations/recover'),
      op: (id) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(id),
      revisions: (id) => db.prepare('SELECT COUNT(*) AS n FROM note_revisions WHERE note_id = ?').get(id).n,
      paste: (text) => page.evaluate(({ view, value }) => {
        // eslint-disable-next-line no-new-func
        const cm = new Function(`return ${view}`)();
        cm.focus();
        cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: value }, selection: { anchor: value.length }, userEvent: 'input.paste' });
      }, { view: VIEW, value: text }),
      markdown: () => createDialog.locator('[data-notes-editor-form]').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      violations: () => page.evaluate(() => window.__policyViolations),
      shot: async (name, target = page) => {
        fs.mkdirSync(SHOTS, { recursive: true });
        await target.screenshot({ path: path.join(SHOTS, name) });
      },
      evidence: (name, data) => {
        fs.mkdirSync(EVIDENCE, { recursive: true });
        fs.writeFileSync(path.join(EVIDENCE, name), `${JSON.stringify(data, null, 2)}\n`);
      },
    };
    await run(t);
    expect(errors).toEqual([]);
    expect(await t.violations().catch(() => [])).toEqual([]);
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

// The authoritative SQLite creation graph (Pages created here, their
// identities, Connections and revisions; the scope's receipts and order).
function graph(t, host) {
  const notes = t.db.prepare('SELECT id, book_id, chapter_id, title, content, hex(content) AS bytes FROM notes WHERE id > 2 ORDER BY id').all()
    .map((n) => ({
      ...n,
      identity: t.db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(n.id)?.operation_id ?? null,
      projects: t.db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(n.id).map((r) => r.project_id),
      revisions: t.revisions(n.id),
    }));
  return {
    notes,
    receipts: t.db.prepare('SELECT operation_id, state, payload_fingerprint FROM creation_operations WHERE target_scope = ? ORDER BY issued_at, operation_id').all(t.scope(host)),
    identities: t.db.prepare('SELECT note_id, operation_id FROM note_creation_operations ORDER BY note_id').all(),
    book: t.db.prepare('SELECT item_type, item_id, sort_order FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(t.book.id),
    chapter: t.db.prepare('SELECT id, sort_order FROM notes WHERE chapter_id = ? ORDER BY sort_order').all(t.chapter.id),
  };
}
async function fillNative(p, title, source) {
  await p.locator('#note-create-title').fill(title);
  await p.locator('#content').fill(source);
}
async function fillEnhanced(t, title, source) {
  await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
  await t.createDialog.locator('[name="title"]').fill(title);
  await t.paste(source);
}
// Opens the enhanced standalone form (optionally a replayed document) and
// waits for its discovery listing.
async function openEnhanced(t, url, { content } = {}) {
  if (content !== undefined) await t.page.route(url, (route) => route.fulfill({ contentType: 'text/html', body: content }), { times: 1 });
  const listed = t.page.waitForResponse((r) => r.request().method() === 'GET' && new URL(r.url()).pathname === '/creation-operations');
  await t.page.goto(url);
  const response = await listed;
  await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
  return (await response.json()).creation;
}
async function nativePrepare(p) {
  const result = p.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/notes/new/prepare');
  await p.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(p.locator('[data-native-creation-notice]')).toBeVisible();
  return (await result).text();
}
async function preparedDocument(p) {
  const html = await nativePrepare(p);
  await expect(p.locator(keyField)).toHaveCount(1);
  return html;
}
async function withNative(browser, t, run) {
  const context = await browser.newContext({ javaScriptEnabled: false, storageState: await t.page.context().storageState() });
  try { await run(await context.newPage(), context); } finally { await context.close(); }
}
const nativeStart = (t, host) => t.origin + t.newPath(host);
const stateOf = (dialog) => dialog.getAttribute('data-creation-state');

// ── A4-F1: cross-mode issuance ──────────────────────────────────────────

for (const host of ['Book', 'Chapter']) {
  for (const racing of [false, true]) {
    test(`A4-F1 ${host}: native K1 held; enhanced Create ${racing ? 'with its issuance request already on its way' : 'with cached discovery clearance'} issues no K2`, async ({ page, browser }) => {
      await withStandalone(page, async (t) => {
        const url = nativeStart(t, host);
        const listing = await openEnhanced(t, url);
        expect(listing.counts).toEqual({ accepted: 0, unused: 0 });
        await fillEnhanced(t, FIRST, BODY);
        let arrived;
        let allowIssue;
        const issueArrived = new Promise((r) => { arrived = r; });
        const issueGate = new Promise((r) => { allowIssue = r; });
        let enhanced;
        if (racing) {
          await page.route(`${t.origin}/creation-operations`, async (route) => {
            if (route.request().method() !== 'POST') return route.fallback();
            arrived();
            await issueGate;
            return route.continue();
          });
          enhanced = create(page).click();
          await issueArrived;
        }
        let original;
        let held;
        try {
          await withNative(browser, t, async (p) => {
            await p.goto(url);
            await fillNative(p, FIRST, BODY);
            await p.locator('#note-projects-form summary').click();
            await p.locator(`#note-projects-form input[value="${t.project.id}"]`).check();
            await preparedDocument(p);
            held = t.holdNextNativePost();
            original = create(p).click();
            await held.arrived;
            const issued = graph(t, host);
            expect(issued.receipts.map((r) => r.state)).toEqual(['issued']);
            const k1 = issued.receipts[0].operation_id;
            if (racing) allowIssue();
            else enhanced = create(page).click();
            await enhanced;
            // The server refused: no K2, no domain POST, the draft is intact,
            // and the original is offered for recovery.
            await expect(t.createDialog.locator('[data-dialog-error-text]')).toContainText(M.issuanceUnresolved);
            await expect(t.panel()).toContainText('not received yet');
            await expect(t.panel().locator(`[data-creation-candidate="${k1}"]`)).toHaveCount(1);
            expect(await t.createDialog.locator('[name="title"]').inputValue()).toBe(FIRST);
            expect(await t.markdown()).toBe(BODY);
            expect(t.creates()).toHaveLength(0);
            expect(t.issues()).toHaveLength(1);
            const beforeRelease = graph(t, host);
            expect(beforeRelease).toEqual(issued);
            // Repeated Create while the original is offered: refused locally.
            await create(page).click();
            await create(page).click();
            expect(t.issues()).toHaveLength(1);
            expect(t.creates()).toHaveLength(0);
            await t.shot(`a4f1-${host.toLowerCase()}-${racing ? 'held-issuance' : 'cached-discovery'}.png`, t.createDialog);
            held.release();
            await original;
            await p.waitForURL(/\/notes\/\d+$/);
            const end = graph(t, host);
            expect(end.notes).toHaveLength(1);
            expect(end.notes[0]).toMatchObject({ title: FIRST, content: BODY, identity: k1, projects: [t.project.id], revisions: 0 });
            expect(end.receipts.map((r) => [r.operation_id, r.state])).toEqual([[k1, 'committed']]);
            expect(end.identities).toEqual([{ note_id: end.notes[0].id, operation_id: k1 }]);
            if (host === 'Chapter') expect(end.chapter.at(-1)).toEqual({ id: end.notes[0].id, sort_order: end.chapter.length - 1 });
            else expect(end.book.at(-1)).toMatchObject({ item_type: 'page', item_id: end.notes[0].id });
            t.evidence(`a4f1-${host.toLowerCase()}-${racing ? 'held-issuance' : 'cached-discovery'}.json`, {
              originalDiscovery: listing.counts, issued, beforeRelease, end, enhancedIssues: t.issues().length, enhancedDomainPosts: t.creates().length,
            });
          });
        } finally {
          allowIssue();
          held?.release();
          await original?.catch(() => {});
          await enhanced?.catch(() => {});
        }
      });
    });
  }
}

test('A4-F1: ordinary clean Book, Chapter and standalone creation stays usable', async ({ page }) => {
  await withStandalone(page, async (t) => {
    for (const host of ['Book', 'Chapter']) {
      await openEnhanced(t, nativeStart(t, host));
      await fillEnhanced(t, `Clean ${host}`, `body ${host}`);
      await create(page).click();
      await page.waitForURL(/\/notes\/\d+$/);
      const end = graph(t, host);
      expect(end.receipts.map((r) => r.state)).toEqual(['committed']);
      expect(end.notes.filter((n) => n.title === `Clean ${host}`)).toHaveLength(1);
    }
    // Book Detail's New Page dialog (the in-place enhanced dialog).
    await page.goto(`${t.origin}/notes/books/${t.book.id}`);
    const dialogOpen = page.locator('[data-dialog-open="note-create-dialog"]').first();
    if (await dialogOpen.count()) {
      await dialogOpen.click();
      await fillEnhanced(t, 'Clean Dialog', 'dialog body');
      await create(page).click();
      await expect.poll(() => t.db.prepare("SELECT COUNT(*) AS n FROM notes WHERE title = 'Clean Dialog'").get().n).toBe(1);
    }
  });
});

// ── A4-F2: replayed native documents keep their operation ───────────────

test('A4-F2: a committed native document replayed with script is recovered, never recreated; Create another makes exactly one separate Page', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Chapter';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      await p.goto(url);
      await fillNative(p, FIRST, BODY);
      await p.locator('#note-projects-form summary').click();
      await p.locator(`#note-projects-form input[value="${t.project.id}"]`).check();
      const html = await preparedDocument(p);
      expect(html).toMatch(/data-native-creation-operation="[0-9a-f]{32}" data-native-creation-mode="fresh"/);
      const k1 = graph(t, host).receipts[0].operation_id;
      // The original commits; its redirect is lost.
      await p.route(`${t.origin}/notes`, async (route) => {
        await route.fetch({ maxRedirects: 0 });
        await route.abort('connectionreset');
      }, { times: 1 });
      await create(p).click().catch(() => {});
      await expect.poll(() => t.op(k1).state).toBe('committed');
      const afterOriginal = graph(t, host);
      const pageId = afterOriginal.notes[0].id;

      // Replay the exact prepared document with script.
      await openEnhanced(t, url, { content: html });
      await expect(t.createDialog.locator(keyField)).toHaveCount(0);
      await expect(t.panel()).toBeVisible();
      await expect(t.panel()).toContainText(M.createdAssociated);
      await expect(t.link('View result')).toHaveAttribute('href', `/notes/${pageId}`);
      await expect(t.action('Create another')).toBeVisible();
      await expect(t.action('Dismiss')).toHaveCount(0);
      expect(await stateOf(t.createDialog)).toBe('created');
      expect(t.recovers()).toHaveLength(1);
      expect(t.closes()).toHaveLength(0);
      expect(await t.createDialog.locator('[name="title"]').inputValue()).toBe(FIRST);
      expect(await t.markdown()).toBe(BODY);
      await t.shot('a4f2-committed-replay.png', t.createDialog);
      // Ordinary Create (twice): nothing issued, nothing sent, nothing changed.
      await create(page).click();
      await create(page).click();
      expect(t.issues()).toHaveLength(0);
      expect(t.creates()).toHaveLength(0);
      const afterOrdinary = graph(t, host);
      expect(afterOrdinary).toEqual(afterOriginal);
      expect(afterOrdinary.notes).toHaveLength(1);
      expect(afterOrdinary.notes[0]).toMatchObject({ title: FIRST, content: BODY, identity: k1, projects: [t.project.id], revisions: 0, chapter_id: t.chapter.id });
      expect(afterOrdinary.identities).toEqual([{ note_id: pageId, operation_id: k1 }]);

      // The supported explicit separate creation: exactly one more Page.
      await t.action('Create another').click();
      await page.waitForURL(/\/notes\/\d+$/);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(2);
      expect(end.receipts.map((r) => r.state)).toEqual(['committed', 'committed']);
      const k2 = end.receipts[1].operation_id;
      expect(k2).not.toBe(k1);
      expect(end.notes[1]).toMatchObject({ title: FIRST, content: BODY, identity: k2, revisions: 0 });
      expect(end.notes[0]).toEqual(afterOrdinary.notes[0]);
      t.evidence('a4f2-committed-replay.json', { afterOriginal, afterOrdinary, end, recovers: t.recovers().length });
    });
  });
});

test('A4-F2: a committed original edited since, and one deleted since, are presented without update or recreation', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    const documents = [];
    await withNative(browser, t, async (p) => {
      for (const title of ['Edited later', 'Deleted later']) {
        await p.goto(url);
        await fillNative(p, title, BODY);
        const html = await preparedDocument(p);
        await create(p).click();
        await p.waitForURL(/\/notes\/\d+$/);
        documents.push({ title, html, id: Number(new URL(p.url()).pathname.split('/').pop()) });
      }
    });
    const [edited, deleted] = documents;
    t.noteService.updateNote(edited.id, { title: 'Edited later', content: 'Changed afterwards' });
    const editedRevisions = t.revisions(edited.id);
    t.noteService.deleteNote(deleted.id);
    const before = graph(t, host);

    await openEnhanced(t, url, { content: edited.html });
    await expect(t.panel()).toContainText(M.createdAssociated);
    await expect(t.link('View result')).toHaveAttribute('href', `/notes/${edited.id}`);
    // The current draft is the rendered one, not the saved Page.
    expect(await t.markdown()).toBe(BODY);
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    expect(t.creates()).toHaveLength(0);

    await openEnhanced(t, url, { content: deleted.html });
    await expect(t.panel()).toContainText(M.deleted);
    await expect(t.action('Create another')).toBeVisible();
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    const end = graph(t, host);
    expect(end).toEqual(before);
    expect(t.revisions(edited.id)).toBe(editedRevisions);
    expect(t.db.prepare('SELECT content FROM notes WHERE id = ?').get(edited.id).content).toBe('Changed afterwards');
    t.evidence('a4f2-edited-deleted.json', { before, end });
  });
});

test('A4-F2: a stale issued native form (never sent) is adopted, not fresh: Check and Cancel; Create issues nothing until it is resolved', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    let html;
    await withNative(browser, t, async (p) => {
      await p.goto(url);
      await fillNative(p, FIRST, BODY);
      html = await preparedDocument(p);
    });
    const k1 = graph(t, host).receipts[0].operation_id;
    await openEnhanced(t, url, { content: html });
    // Case C (unbound): the server has no record of its values yet.
    await expect(t.panel()).toContainText('no record of its values yet');
    await expect(t.action('Check result')).toBeVisible();
    await expect(t.action('Cancel original submission')).toBeVisible();
    await expect(t.panel().getByRole('button', { name: 'Verify re-entered values' })).toHaveCount(0);
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    expect(t.creates()).toHaveLength(0);
    // Explicit Close (confirmed) lets the draft become a new creation.
    await t.action('Cancel original submission').click();
    await expect.poll(() => t.op(k1).state).toBe('closed');
    await create(page).click();
    await page.waitForURL(/\/notes\/\d+$/);
    const end = graph(t, host);
    expect(end.receipts.map((r) => r.state)).toEqual(['closed', 'committed']);
    expect(end.notes).toHaveLength(1);
    expect(end.notes[0].identity).toBe(end.receipts[1].operation_id);
    t.evidence('a4f2-stale-issued.json', { end });
  });
});

test('A4-F2: a retained accepted native form verifies the original under its recovery ticket; a changed draft cannot claim it', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Chapter';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    let retained;
    await withNative(browser, t, async (p) => {
      await p.goto(url);
      await fillNative(p, FIRST, BODY);
      await preparedDocument(p);
      t.db.exec("CREATE TEMP TRIGGER wp04af3_fail BEFORE INSERT ON note_creation_operations BEGIN SELECT RAISE(ABORT, 'held'); END");
      const answer = p.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/notes');
      await create(p).click();
      retained = await (await answer).text();
      t.db.exec('DROP TRIGGER temp.wp04af3_fail');
    });
    expect(retained).toMatch(/data-native-creation-mode="retained"/);
    const k1 = graph(t, host).receipts[0].operation_id;
    expect(t.op(k1).state).toBe('accepted');
    await openEnhanced(t, url, { content: retained });
    await expect(t.panel().getByRole('button', { name: 'Verify re-entered values' })).toBeVisible();
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    // A changed draft is refused by the server (payload mismatch), unchanged.
    await t.paste('Changed draft');
    await t.panel().getByRole('button', { name: 'Verify re-entered values' }).click();
    await expect(t.panel()).toContainText('do not match the original submission');
    expect(graph(t, host).notes).toHaveLength(0);
    await t.paste(BODY);
    await t.panel().getByRole('button', { name: 'Verify re-entered values' }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    const end = graph(t, host);
    expect(end.notes).toHaveLength(1);
    expect(end.notes[0]).toMatchObject({ title: FIRST, content: BODY, identity: k1 });
    expect(end.receipts.map((r) => r.state)).toEqual(['committed']);
    expect(t.issues()).toHaveLength(0);
    t.evidence('a4f2-retained-accepted.json', { end });
  });
});

test('A4-F2: a failed specific recovery read keeps the draft and fences creation; Check for earlier submissions recovers it', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    let html;
    await withNative(browser, t, async (p) => {
      await p.goto(url);
      await fillNative(p, FIRST, BODY);
      html = await preparedDocument(p);
      await create(p).click();
      await p.waitForURL(/\/notes\/\d+$/);
    });
    await page.route(`${t.origin}/creation-operations/recover`, (route) => route.abort('connectionreset'), { times: 1 });
    // The failed specific read ends the attempt before any listing is read.
    await page.route(url, (route) => route.fulfill({ contentType: 'text/html', body: html }), { times: 1 });
    await page.goto(url);
    await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
    await expect(t.panel()).toContainText(M.discoveryUnavailable);
    expect(await t.markdown()).toBe(BODY);
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    expect(await t.createDialog.locator('[name="title"]').inputValue()).toBe(FIRST);
    await t.action('Check for earlier submissions').click();
    await expect(t.panel()).toContainText(M.createdAssociated);
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    expect(graph(t, host).notes).toHaveLength(1);
  });
});

test('A4-F2: delayed initialization — Create pressed while the association is still being read sends nothing', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = nativeStart(t, host);
    await openEnhanced(t, url);
    let html;
    await withNative(browser, t, async (p) => {
      await p.goto(url);
      await fillNative(p, FIRST, BODY);
      html = await preparedDocument(p);
      await create(p).click();
      await p.waitForURL(/\/notes\/\d+$/);
    });
    let allow;
    const gate = new Promise((r) => { allow = r; });
    await page.route(`${t.origin}/creation-operations/recover`, async (route) => { await gate; return route.continue(); }, { times: 1 });
    await page.route(url, (route) => route.fulfill({ contentType: 'text/html', body: html }), { times: 1 });
    await page.goto(url);
    await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
    await create(page).click();
    expect(t.issues()).toHaveLength(0);
    allow();
    await expect(t.panel()).toContainText(M.createdAssociated);
    expect(t.issues()).toHaveLength(0);
    expect(t.creates()).toHaveLength(0);
    expect(graph(t, host).notes).toHaveLength(1);
  });
});

// WP04A-F4 (F2c): the server's not-found is privacy-preserving (unknown id,
// another owner or scope, removed by a restore all look the same), and it is
// no proof that the form's draft is a fresh creation. The form keeps a
// generic unavailable-original guard, shows nothing of the foreign operation,
// and continues only by an explicit Create another.
test('A4-F2/F4: an association that is not this owner\'s here (wrong scope, unknown id) is a generic unavailable original; only Create another continues', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const url = nativeStart(t, 'Book');
    await openEnhanced(t, url);
    let chapterHtml;
    await withNative(browser, t, async (p) => {
      await p.goto(nativeStart(t, 'Chapter'));
      await fillNative(p, FIRST, BODY);
      chapterHtml = await preparedDocument(p);
    });
    const chapterOp = chapterHtml.match(/data-native-creation-operation="([0-9a-f]{32})"/)[1];
    // A Book form carrying the Chapter operation's id, and one with an unknown id.
    const bookHtml = await (await page.request.get(url)).text();
    const marker = (id) => `<input type="hidden" data-native-creation-operation="${id}" data-native-creation-mode="fresh">`;
    for (const id of [chapterOp, 'f'.repeat(32)]) {
      const forged = bookHtml.replace(/(<form id="note-form"[^>]*>)/, `$1${marker(id)}`);
      expect(forged).toContain(marker(id));
      await openEnhanced(t, url, { content: forged });
      await expect(t.panel()).toBeVisible();
      await expect(t.panel()).toContainText('The earlier submission associated with this form is no longer available.');
      await expect(t.panel().getByRole('link', { name: 'View result' })).toHaveCount(0);
      await expect(t.panel().locator('[data-creation-candidate]')).toHaveCount(0);
      expect(await t.panel().textContent()).not.toContain(chapterOp);
      const issues = t.issues().length;
      await create(page).click();
      await page.waitForTimeout(300);
      expect(t.issues()).toHaveLength(issues);
      expect(t.creates()).toHaveLength(0);
    }
    await fillEnhanced(t, 'Normal', 'normal body');
    await create(page).click();
    await page.waitForTimeout(300);
    expect(t.creates()).toHaveLength(0);
    await t.action('Create another').click();
    await page.waitForURL(/\/notes\/\d+$/);
    expect(graph(t, 'Book').receipts.map((r) => r.state)).toEqual(['committed']);
    expect(t.op(chapterOp).state).toBe('issued');
  });
});
