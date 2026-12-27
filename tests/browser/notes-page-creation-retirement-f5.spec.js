// WP04A-F5 — a completed associated New Page form is retired, never left as
// an ordinary fresh form that still holds (or restores) the original draft.
// Production bundle, the production application context and real disposable
// SQLite databases.
//
// The two WP04A-R4 reproductions, repeated exactly, must now hold:
//   1. a replayed native original (title, empty body, no Connections), Review
//      changes acquired by the receiving Edit Page, that Edit discarded, New
//      Page reopened: the form is genuinely fresh, and ordinary Create cannot
//      recreate the original;
//   2. Discard newer changes, its navigation, then Back restoring the page
//      from the back-forward cache: the restored form is fresh too.
// Plus the lifecycle around them: body and Connections, a failed handoff, a
// receiving Save, Back with an ordinary reload, Forward and repeated reopen,
// explicit Create another, and genuine fresh creation afterwards.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:http';
import { createApplicationContext, shelfOf, pagesOf } from '../helpers/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { installationAuthentication } from '../helpers/native-authentication-double.js';
import { closeDatabase } from '../../src/db.js';
import { openTestDatabase } from '../helpers/database.js';

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04AF5_SHOTS
  ? path.resolve(process.env.NOTES_WP04AF5_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f5/screens/', import.meta.url));
const EVIDENCE = process.env.NOTES_WP04AF5_EVIDENCE
  ? path.resolve(process.env.NOTES_WP04AF5_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f5/sqlite/', import.meta.url));

const FIRST = 'Original A';
const keyField = 'input[name="_creationOperation"]';
const create = (page) => page.getByRole('button', { name: 'Create', exact: true });

async function withStandalone(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04af5-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const databasePath = path.join(root, 'test.db');
  const migrationsDir = fileURLToPath(new URL('../../migrations', import.meta.url));
  const initial = openTestDatabase(databasePath);
  let server;
  let ctx;
  try {
    const authentication = installationAuthentication(appDataRoot);
    ctx = createApplicationContext({ appName: 'CreatorCrate', projectsRoot, appOpts: {
      appDataRoot,
      databasePath,
      migrationsDir,
      authentication,
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
    } }, initial);
    server = createServer((req, res) => ctx.handleRequest(req, res)).listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const { projectService } = ctx.app.locals;
    const noteRecords = pagesOf(ctx.app);
    const shelf = shelfOf(ctx.app);
    const project = projectService.create({ title: 'Alpha Project', status: 'tbd' });
    const book = shelf.createBook({ title: 'Lore' });
    const chapter = shelf.createChapter({ bookId: book.id, title: 'First Chapter' });
    noteRecords.createNote({ chapterId: chapter.id, title: 'Existing Chapter Page' });
    noteRecords.createNote({ bookId: book.id, title: 'Existing Direct Page' });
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
      window.__pageshows = [];
      window.addEventListener('pageshow', (event) => { window.__pageshows.push(event.persisted); });
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    const createDialog = page.locator('#note-create-dialog');
    const panel = () => createDialog.locator('[data-creation-recovery]');
    const t = {
      get db() { return ctx.db; },
      ctx, origin, page, project, book, chapter, requests, errors, createDialog, panel,
      action: (name) => panel().getByRole('button', { name, exact: true }),
      viewResult: () => panel().getByRole('link', { name: 'View result' }),
      newPath: (host) => (host === 'Chapter' ? `/notes/new?chapterId=${chapter.id}` : `/notes/new?bookId=${book.id}`),
      scope: (host) => (host === 'Chapter' ? `chapter:${chapter.id}` : `book:${book.id}`),
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === '/notes'),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      markdown: () => createDialog.locator('[data-notes-editor-form]').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      violations: () => page.evaluate(() => window.__policyViolations),
      pageshows: () => page.evaluate(() => window.__pageshows),
      shot: async (name) => {
        fs.mkdirSync(SHOTS, { recursive: true });
        await page.screenshot({ path: path.join(SHOTS, name) });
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
    try { ctx?.comicRuntime?.stop?.(); } catch { /* best-effort */ }
    try { ctx?.app?.locals?.comicMediaService?.stop?.(); } catch { /* best-effort */ }
    try { if (ctx?.db?.open) closeDatabase(ctx.db); } catch { /* best-effort */ }
    try { if (initial.open) closeDatabase(initial); } catch { /* best-effort */ }
    fs.rmSync(root, { recursive: true, force: true });
  }
}

function graph(t, host) {
  const db = t.db;
  const identity = (id) => db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(id)?.operation_id ?? null;
  const notes = db.prepare('SELECT id, book_id, chapter_id, title, content, hex(content) AS bytes FROM notes WHERE id > 2 ORDER BY id').all()
    .map((n) => ({
      ...n,
      identity: identity(n.id),
      projects: db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(n.id).map((r) => r.project_id),
      revisions: db.prepare('SELECT COUNT(*) AS n FROM note_revisions WHERE note_id = ?').get(n.id).n,
    }));
  const receipts = db.prepare('SELECT operation_id, state, payload_fingerprint FROM creation_operations WHERE target_scope = ? ORDER BY issued_at, operation_id').all(t.scope(host));
  return { notes, receipts };
}

async function openEnhanced(t, url, { content } = {}) {
  if (content !== undefined) await t.page.route(url, (route) => route.fulfill({ contentType: 'text/html', body: content }), { times: 1 });
  const listed = t.page.waitForResponse((r) => r.request().method() === 'GET' && new URL(r.url()).pathname === '/creation-operations');
  await t.page.goto(url);
  await listed;
  await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
}

async function withNative(browser, t, run) {
  const context = await browser.newContext({ javaScriptEnabled: false, storageState: await t.page.context().storageState() });
  try { await run(await context.newPage()); } finally { await context.close(); }
}

// Native (no script): prepare, then commit; the prepared document is kept.
async function commitNative(t, p, url, { title, body, projectId = null }) {
  await p.goto(url);
  await p.locator('#note-create-title').fill(title);
  await p.locator('#content').fill(body);
  if (projectId !== null) {
    const option = p.locator(`input[name="projectIds[]"][value="${projectId}"]`);
    await p.locator('details[data-cc-dropdown]').filter({ has: option }).locator('summary').click();
    await option.check();
  }
  const prepared = p.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/notes/new/prepare');
  await create(p).click();
  await expect(p.locator('[data-native-creation-notice]')).toBeVisible();
  await expect(p.locator(keyField)).toHaveCount(1);
  const html = await (await prepared).text();
  await create(p).click();
  await p.waitForURL(/\/notes\/\d+$/);
  const id = Number(new URL(p.url()).pathname.split('/').pop());
  const operationId = t.db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(id).operation_id;
  return { html, id, operationId };
}

const urlFor = (t, host) => t.origin + t.newPath(host);
const pathOf = (t) => new URL(t.page.url()).pathname;

// The committed original, replayed with script (its prepared document).
async function replayOriginal(t, browser, host, original) {
  await openEnhanced(t, urlFor(t, host));
  let a;
  await withNative(browser, t, async (p) => { a = await commitNative(t, p, urlFor(t, host), original); });
  await openEnhanced(t, urlFor(t, host), { content: a.html });
  await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
  return a;
}

async function reviewAcquired(t, a, newerTitle) {
  await t.createDialog.locator('[name="title"]').fill(newerTitle);
  await t.action('Review changes').click();
  const edit = t.page.locator('#note-edit-dialog');
  await expect(edit).toBeVisible();
  await expect(edit.locator('[name="title"]')).toHaveValue(newerTitle);
  expect(pathOf(t)).toBe(t.newPath('Book').split('?')[0]);
  return edit;
}

async function discardEdit(t, edit) {
  await edit.getByRole('button', { name: 'Close Edit Page' }).click();
  const confirm = t.page.locator('#app-confirmation-dialog');
  if (await confirm.isVisible()) await confirm.getByRole('button', { name: /Discard/ }).click();
  await expect(edit).toBeHidden();
}

async function reopenNewPage(t) {
  const opener = t.page.locator('[data-dialog-open="note-create-dialog"]').first();
  if (!(await t.createDialog.isVisible())) await opener.click();
  await expect(t.createDialog).toBeVisible();
}

async function closeNewPage(t) {
  await t.createDialog.getByRole('button', { name: /^Close/ }).first().click();
  const confirm = t.page.locator('#app-confirmation-dialog');
  if (await confirm.isVisible().catch(() => false)) await confirm.getByRole('button', { name: /Discard/ }).click();
  await expect(t.createDialog).toBeHidden();
}

// What the reopened form holds: values, Connections, markers, history.
async function formState(t) {
  const form = t.createDialog.locator('[data-notes-editor-form]');
  return form.evaluate((node) => ({
    title: node.querySelector('[name="title"]').value,
    titleDefault: node.querySelector('[name="title"]').defaultValue,
    body: node.__creatorCrateNotesEditor.getMarkdown(),
    sourceDefault: node.querySelector('[data-notes-editor-source]')?.defaultValue ?? null,
    projectIds: new FormData(node).getAll('projectIds[]').filter(Boolean),
    assetIds: new FormData(node).getAll('assetIds[]').filter(Boolean),
    parent: { bookId: node.querySelector('[name="bookId"]')?.value ?? null, chapterId: node.querySelector('[name="chapterId"]')?.value ?? null },
    nativeAssociation: node.querySelectorAll('input[data-native-creation-operation]').length,
    nativeTicket: node.querySelectorAll('input[name="_creationOperation"]').length,
  }));
}

async function undoLeavesEmpty(t) {
  await t.createDialog.locator('.cm-content').click();
  await t.page.keyboard.press('Control+z');
  await t.page.keyboard.press('Control+z');
  return t.markdown();
}

// Ordinary Create on the reopened form: whatever it does, it never
// recreates the original (no second Page, no second committed receipt with
// the original's payload fingerprint).
async function ordinaryCreateCannotRecreate(t, host, a) {
  const before = graph(t, host);
  const issues = t.issues().length;
  const creates = t.creates().length;
  const original = before.receipts.find((r) => r.operation_id === a.operationId);
  await create(t.page).click();
  await t.page.waitForTimeout(1200);
  const after = graph(t, host);
  expect(after.notes).toEqual(before.notes);
  expect(after.receipts.filter((r) => r.state === 'committed')).toEqual(before.receipts.filter((r) => r.state === 'committed'));
  expect(after.receipts.filter((r) => r.payload_fingerprint === original.payload_fingerprint)).toEqual([original]);
  return { issues: t.issues().length - issues, creates: t.creates().length - creates, receiptsAdded: after.receipts.filter((r) => !before.receipts.some((b) => b.operation_id === r.operation_id)), location: pathOf(t) };
}

// A genuinely fresh form still creates normally through issuance.
async function freshCreation(t, host, title) {
  const before = graph(t, host);
  const issues = t.issues().length;
  await t.createDialog.locator('[name="title"]').fill(title);
  await create(t.page).click();
  await t.page.waitForURL(/\/notes\/\d+$/);
  const after = graph(t, host);
  const added = after.notes.filter((n) => !before.notes.some((b) => b.id === n.id));
  expect(added).toHaveLength(1);
  expect(added[0]).toMatchObject({ title, content: '', book_id: t.book.id, chapter_id: null, revisions: 0, projects: [] });
  expect(added[0].identity).toMatch(/^[0-9a-f]{32}$/);
  expect(t.issues().length - issues).toBe(1);
  expect(pathOf(t)).toBe(`/notes/${added[0].id}`);
  return added[0];
}

const FRESH = { title: '', titleDefault: '', body: '', sourceDefault: '', projectIds: [], assetIds: [], nativeAssociation: 0, nativeTicket: 0 };

// Chromium as Playwright launches it disables the back-forward cache; this
// file lets it work (the reviewer's established setup). Case J keeps its own
// document out of the cache, so its Back is an ordinary reload.
test.use({ launchOptions: { ignoreDefaultArgs: ['--disable-back-forward-cache'] } });

test.describe('with the back-forward cache enabled', () => {

  test('R4-1 exact: Review changes acquired, receiving Edit discarded, New Page reopened: fresh, and ordinary Create cannot recreate A', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      const edit = await reviewAcquired(t, a, 'Newer title');
      await discardEdit(t, edit);
      await reopenNewPage(t);
      const state = await formState(t);
      expect(state).toMatchObject({ ...FRESH, parent: { bookId: String(t.book.id), chapterId: null } });
      await expect(t.panel()).toBeHidden();
      await t.shot('r4-1-review-reopened-fresh.png');
      const attempt = await ordinaryCreateCannotRecreate(t, host, a);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(1);
      expect(end.notes[0]).toMatchObject({ id: a.id, title: FIRST, content: '', revisions: 0, identity: a.operationId });
      const fresh = await freshCreation(t, host, 'Genuinely new B');
      t.evidence('r4-1-review-discard-reopen.json', { original: a.operationId, reopened: state, attempt, afterAttempt: end, fresh, final: graph(t, host) });
    });
  });

  test('R4-2 exact: Discard newer changes, navigation, Back from the back-forward cache: restored form is fresh; Forward and repeated reopen stay fresh', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      await t.createDialog.locator('[name="title"]').fill('Discard this');
      await t.action('Discard newer changes').click();
      await page.waitForURL(`${t.origin}/notes/${a.id}`);
      await page.goBack({ waitUntil: 'commit', timeout: 10000 });
      expect(pathOf(t)).toBe('/notes/new');
      const shows = await t.pageshows();
      expect(shows.at(-1)).toBe(true);
      await reopenNewPage(t);
      const restored = await formState(t);
      expect(restored).toMatchObject(FRESH);
      expect(await undoLeavesEmpty(t)).toBe('');
      await t.shot('r4-2-discard-back-bfcache-fresh.png');
      const attempt = await ordinaryCreateCannotRecreate(t, host, a);
      // Forward, Back again, and repeated close/reopen.
      const cycles = [];
      if (pathOf(t) === '/notes/new') {
        await page.goForward({ waitUntil: 'commit', timeout: 10000 });
        expect(pathOf(t)).toBe(`/notes/${a.id}`);
        await page.goBack({ waitUntil: 'commit', timeout: 10000 });
        cycles.push({ persisted: (await t.pageshows()).at(-1) });
        for (let i = 0; i < 2; i += 1) {
          if (await t.createDialog.isVisible()) await closeNewPage(t);
          await reopenNewPage(t);
          const s = await formState(t);
          expect(s).toMatchObject({ title: '', body: '', projectIds: [], nativeAssociation: 0 });
          cycles.push(s);
        }
      }
      const end = graph(t, host);
      expect(end.notes).toHaveLength(1);
      expect(end.notes[0]).toMatchObject({ id: a.id, title: FIRST, revisions: 0, identity: a.operationId });
      t.evidence('r4-2-discard-back-bfcache.json', { original: a.operationId, pageshows: shows, restored, attempt, cycles, final: end });
    });
  });

  test('B/C: original with Markdown body and a Project Connection: Review acquired then discarded, reopened form holds none of it (clean history)', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '# Heading\n\nBody of A', projectId: t.project.id });
      // A native textarea submits CRLF line breaks; the source is kept exactly.
      expect(graph(t, host).notes[0]).toMatchObject({ projects: [t.project.id], content: '# Heading\r\n\r\nBody of A' });
      const edit = await reviewAcquired(t, a, 'Newer title');
      await discardEdit(t, edit);
      await reopenNewPage(t);
      const state = await formState(t);
      expect(state).toMatchObject(FRESH);
      expect(await undoLeavesEmpty(t)).toBe('');
      const attempt = await ordinaryCreateCannotRecreate(t, host, a);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(1);
      expect(end.notes[0]).toMatchObject({ id: a.id, title: FIRST, content: '# Heading\r\n\r\nBody of A', projects: [t.project.id], revisions: 0 });
      t.evidence('bc-body-connections-review-discard.json', { original: a.operationId, reopened: state, attempt, final: end });
    });
  });

  test('P: explicit Create another completes and retires the form; Back from the cache shows a fresh form', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      await t.createDialog.locator('[name="title"]').fill('Explicit B');
      await t.action('Create another').click();
      await page.waitForURL(/\/notes\/\d+$/);
      const b = graph(t, host).notes.find((n) => n.title === 'Explicit B');
      expect(b).toBeTruthy();
      expect(pathOf(t)).toBe(`/notes/${b.id}`);
      await page.goBack({ waitUntil: 'commit', timeout: 10000 });
      const shows = await t.pageshows();
      await reopenNewPage(t);
      const restored = await formState(t);
      expect(restored).toMatchObject(FRESH);
      const attemptA = await ordinaryCreateCannotRecreate(t, host, a);
      const end = graph(t, host);
      expect(end.notes.map((n) => n.title)).toEqual([FIRST, 'Explicit B']);
      t.evidence('p-create-another-back.json', { original: a.operationId, pageshows: shows, restored, attemptA, final: end });
    });
  });
});

test.describe('lifecycle around the handoff', () => {
  test('E: a failed Review handoff keeps the original guarded with the newer draft; the retry then hands it off', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      await t.createDialog.locator('[name="title"]').fill('Newer title');
      await page.route(`${t.origin}/notes/${a.id}`, (route) => route.fulfill({ status: 503 }), { times: 1 });
      await t.action('Review changes').click();
      await expect(t.createDialog).toBeVisible();
      await expect(t.createDialog.locator('[name="title"]')).toHaveValue('Newer title');
      await expect(t.action('Review changes')).toBeVisible();
      const issues = t.issues().length;
      const creates = t.creates().length;
      await create(page).click();
      await create(page).click();
      await page.waitForTimeout(500);
      expect(t.issues()).toHaveLength(issues);
      expect(t.creates()).toHaveLength(creates);
      await expect(t.createDialog.locator('[name="title"]')).toHaveValue('Newer title');
      const edit = await reviewAcquired(t, a, 'Newer title');
      await expect(edit).toBeVisible();
      t.evidence('e-review-failed-then-retried.json', { original: a.operationId, issues: t.issues().length, creates: t.creates().length, final: graph(t, host) });
    });
  });

  test('F: Review acquired, receiving Edit saved: original A updated with one revision, canonical URL, no new Page', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      const edit = await reviewAcquired(t, a, 'Saved newer title');
      await edit.getByRole('button', { name: 'Save', exact: true }).click();
      await page.waitForURL(`${t.origin}/notes/${a.id}`);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(1);
      expect(end.notes[0]).toMatchObject({ id: a.id, title: 'Saved newer title', revisions: 1, identity: a.operationId });
      expect(end.receipts.filter((r) => r.state === 'committed')).toHaveLength(1);
      t.evidence('f-review-save.json', { original: a.operationId, final: end });
    });
  });

  test('J: Discard newer changes then Back with an ordinary reload: a fresh server form, creating normally', async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const host = 'Book';
      const a = await replayOriginal(t, browser, host, { title: FIRST, body: '' });
      // This document is kept out of the back-forward cache (an unload
      // listener and a held Web Lock), so Back loads the page again.
      await page.evaluate(() => {
        window.addEventListener('unload', () => {});
        navigator.locks?.request('wp04a-f5-no-bfcache', () => new Promise(() => {}));
      });
      await t.createDialog.locator('[name="title"]').fill('Discard this');
      await t.action('Discard newer changes').click();
      await page.waitForURL(`${t.origin}/notes/${a.id}`);
      await page.goBack({ waitUntil: 'commit', timeout: 10000 });
      expect(pathOf(t)).toBe('/notes/new');
      await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
      await page.waitForTimeout(1000);
      const shows = await t.pageshows();
      expect(shows.at(-1)).toBe(false);
      await reopenNewPage(t);
      await expect(t.createDialog.locator('.cm-editor')).toHaveCount(1);
      const restored = await formState(t);
      expect(restored).toMatchObject({ title: '', body: '', projectIds: [], nativeAssociation: 0, nativeTicket: 0 });
      const fresh = await freshCreation(t, host, 'After reload B');
      t.evidence('j-discard-back-reload.json', { original: a.operationId, pageshows: shows, restored, fresh, final: graph(t, host) });
    });
  });

  test('S: a clean standalone visit creates normally; its completed form is fresh afterwards', async ({ page }) => {
    await withStandalone(page, async (t) => {
      const host = 'Chapter';
      await openEnhanced(t, urlFor(t, host));
      expect(await formState(t)).toMatchObject({ ...FRESH, parent: { bookId: null, chapterId: String(t.chapter.id) } });
      await t.createDialog.locator('[name="title"]').fill('Clean C');
      await create(page).click();
      await page.waitForURL(/\/notes\/\d+$/);
      const end = graph(t, host);
      expect(end.notes.map((n) => n.title)).toEqual(['Clean C']);
      expect(end.notes[0]).toMatchObject({ chapter_id: t.chapter.id, revisions: 0 });
      expect(t.issues()).toHaveLength(1);
      expect(t.creates()).toHaveLength(1);
      t.evidence('s-clean-creation.json', { final: end });
    });
  });
});
