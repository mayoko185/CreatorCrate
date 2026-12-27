// WP04A-F4 — a replayed native New Page form keeps ownership of its own
// earlier operation, independently of whichever earlier submission the
// recovery panel presents. Production bundle, the production application
// context (so a managed restore really swaps the database), and real
// disposable SQLite databases.
//
// The three WP04A-R3 reproductions, repeated exactly, must now hold:
//   F2a — selecting and resolving another candidate (Cancel, or it commits)
//         never resolves the form's own committed original;
//   F2b — the form's own deleted result offers no Dismiss, and nothing
//         presentation-only authorizes an ordinary recreation;
//   F2c — after a managed restore removed the original and its receipt,
//         the generic not-found keeps an unavailable-original guard.
// Only an explicit Create another (still through the server's exclusive
// issuance) starts a separate Page.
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
import { readCreationGeneration } from '../../src/data/creation-operation-repository.js';
import { openTestDatabase } from '../helpers/database.js';
import { createNativeRestoreDouble } from '../helpers/native-restore-double.js';

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04AF4_SHOTS
  ? path.resolve(process.env.NOTES_WP04AF4_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f4/screens/', import.meta.url));
const EVIDENCE = process.env.NOTES_WP04AF4_EVIDENCE
  ? path.resolve(process.env.NOTES_WP04AF4_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-f4/sqlite/', import.meta.url));

const FIRST = 'Original A';
const BODY = 'Identical source and intent';
const M = {
  createdAssociated: 'This form was already submitted, and its Page was created.',
  deleted: 'The original submission created a record that has since been deleted.',
  explicitChoice: 'Nothing new is created from this form unless you choose Create another.',
  ownerHeld: "This form's own earlier submission still needs your decision.",
  ownerUnavailable: 'The earlier submission associated with this form is no longer available. Review your draft before creating another.',
  otherClosed: 'The earlier submission you reviewed was cancelled and will not run.',
  otherCreated: 'The earlier submission you reviewed was created.',
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it',
};
const BACK = "Back to this form's submission";
const keyField = 'input[name="_creationOperation"]';
const create = (page) => page.getByRole('button', { name: 'Create', exact: true });

async function withStandalone(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04af4-'));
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
    const backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir });
    // The production context: a restore from Settings rebuilds the app
    // around the restored database (app-context.js replaceDatabase).
    ctx = createApplicationContext({ appName: 'CreatorCrate', projectsRoot, appOpts: {
      appDataRoot,
      databasePath,
      migrationsDir,
      backupService,
      hostedDatabase: backupService.hostedDatabase,
      authentication,
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
    } }, initial);
    // A genuine native POST /notes can be held before admission.
    let gate = null;
    server = createServer((req, res) => {
      if (gate && req.method === 'POST' && req.url === '/notes') {
        const current = gate;
        gate = null;
        current.arrive();
        current.wait.then(() => ctx.handleRequest(req, res));
        return;
      }
      ctx.handleRequest(req, res);
    }).listen(0, '127.0.0.1');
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
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    const createDialog = page.locator('#note-create-dialog');
    const panel = () => createDialog.locator('[data-creation-recovery]');
    const t = {
      holdNextNativePost() {
        let release;
        let arrive;
        const arrived = new Promise((resolve) => { arrive = resolve; });
        const wait = new Promise((resolve) => { release = resolve; });
        gate = { arrive, wait };
        return { arrived, release };
      },
      get db() { return ctx.db; },
      ctx, origin, page, project, book, chapter, requests, errors, createDialog, panel,
      action: (name) => panel().getByRole('button', { name, exact: true }),
      viewResult: () => panel().getByRole('link', { name: 'View result' }),
      newPath: (host) => (host === 'Chapter' ? `/notes/new?chapterId=${chapter.id}` : `/notes/new?bookId=${book.id}`),
      scope: (host) => (host === 'Chapter' ? `chapter:${chapter.id}` : `book:${book.id}`),
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === '/notes'),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      recovers: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations/recover'),
      op: (id) => ctx.db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(id),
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

// Native (no script) preparation: the document that carries the ticket.
async function prepareNative(t, p, url, title, source) {
  await p.goto(url);
  await p.locator('#note-create-title').fill(title);
  await p.locator('#content').fill(source);
  await p.locator('#note-projects-form summary').click();
  await p.locator(`#note-projects-form input[value="${t.project.id}"]`).check();
  const result = p.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/notes/new/prepare');
  await create(p).click();
  await expect(p.locator('[data-native-creation-notice]')).toBeVisible();
  await expect(p.locator(keyField)).toHaveCount(1);
  return (await result).text();
}

async function commitNative(t, p, url, title, source) {
  const html = await prepareNative(t, p, url, title, source);
  await create(p).click();
  await p.waitForURL(/\/notes\/\d+$/);
  const id = Number(new URL(p.url()).pathname.split('/').pop());
  const operationId = t.db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(id).operation_id;
  return { html, id, operationId };
}

// Ordinary Create, pressed repeatedly, sends nothing at all.
async function ordinaryCreateSendsNothing(t, host) {
  const before = graph(t, host);
  const issues = t.issues().length;
  const creates = t.creates().length;
  for (let i = 0; i < 2; i += 1) await create(t.page).click();
  await t.page.waitForTimeout(300);
  expect(t.issues()).toHaveLength(issues);
  expect(t.creates()).toHaveLength(creates);
  expect(graph(t, host)).toEqual(before);
  expect(await t.markdown()).toBe(BODY);
  await expect(t.createDialog.locator('[name="title"]')).toHaveValue(FIRST);
}

// The continuation is reachable and operable from the keyboard.
async function continuationAccessible(t, name = 'Create another') {
  const control = t.action(name);
  await expect(control).toBeVisible();
  await expect(control).toBeEnabled();
  await control.focus();
  await expect(control).toBeFocused();
  const box = await control.boundingBox();
  const width = t.page.viewportSize().width;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(width);
  expect(await t.page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
}

test('F2a: selecting and cancelling another candidate keeps the committed original; ordinary Create sends nothing; Create another stays explicit', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = t.origin + t.newPath(host);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      const a = await commitNative(t, p, url, FIRST, BODY);
      await prepareNative(t, p, url, 'Separate unsent form', 'Unsent');
      const k2 = graph(t, host).receipts.find((r) => r.state === 'issued');
      await openEnhanced(t, url, { content: a.html });
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      await expect(t.panel().locator(`[data-creation-candidate="${k2.operation_id}"]`)).toBeVisible();
      const before = graph(t, host);
      await t.panel().locator(`[data-creation-action="select:${k2.operation_id}"]`).click();
      await expect(t.panel()).toContainText(M.ownerHeld);
      await t.action('Cancel original submission').click();
      await expect.poll(() => t.op(k2.operation_id).state).toBe('closed');
      await expect(t.panel()).toContainText(M.otherClosed);
      await expect(t.panel()).toContainText(M.ownerHeld);
      await expect(t.panel()).not.toContainText('You can submit your current draft as a new creation');
      await expect(t.action('Dismiss')).toHaveCount(0);
      const viewAfterCancel = await t.panel().textContent();
      await t.shot('f2a-candidate-closed-desktop.png', t.createDialog);
      await ordinaryCreateSendsNothing(t, host);
      await continuationAccessible(t);
      await continuationAccessible(t, BACK);
      // Back to the form's own original: its result is presented again.
      await t.action(BACK).click();
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      await expect(t.panel()).toContainText(M.createdAssociated);
      await ordinaryCreateSendsNothing(t, host);
      const held = graph(t, host);
      expect(held.notes).toHaveLength(1);
      expect(held.notes[0].identity).toBe(a.operationId);
      expect(held.receipts.map((r) => [r.operation_id, r.state])).toEqual([[a.operationId, 'committed'], [k2.operation_id, 'closed']]);
      // Narrow viewport: the decision stays reachable without sideways scroll.
      await page.setViewportSize({ width: 375, height: 812 });
      await continuationAccessible(t);
      await t.shot('f2a-original-restored-narrow.png');
      await page.setViewportSize({ width: 1280, height: 720 });
      expect(t.issues()).toHaveLength(0);
      expect(t.creates()).toHaveLength(0);
      t.evidence('f2a-candidate-close.json', { before, viewAfterCancel, held, issues: t.issues().length, enhancedCreates: t.creates().length });
    });
  });
});

test('F2a (commit): another candidate that commits while being resolved neither completes nor releases the form', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Chapter';
    const url = t.origin + t.newPath(host);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      const a = await commitNative(t, p, url, FIRST, BODY);
      await prepareNative(t, p, url, 'Separate held form', 'Held');
      const k2 = graph(t, host).receipts.find((r) => r.state === 'issued');
      // K2's own native Create is held before admission.
      const gate = t.holdNextNativePost();
      const k2Create = create(p).click();
      await gate.arrived;
      await openEnhanced(t, url, { content: a.html });
      await t.panel().locator(`[data-creation-action="select:${k2.operation_id}"]`).click();
      await expect(t.panel()).toContainText(M.ownerHeld);
      gate.release();
      await k2Create;
      await p.waitForURL(/\/notes\/\d+$/);
      await expect.poll(() => t.op(k2.operation_id).state).toBe('committed');
      await t.action('Check result').click();
      await expect(t.panel()).toContainText(M.otherCreated);
      await expect(t.panel()).toContainText(M.ownerHeld);
      // Never the host's success path: still on the form, draft intact.
      expect(new URL(page.url()).pathname).toBe('/notes/new');
      await ordinaryCreateSendsNothing(t, host);
      await t.action(BACK).click();
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      await ordinaryCreateSendsNothing(t, host);
      const held = graph(t, host);
      expect(held.notes.map((n) => [n.title, n.identity])).toEqual([[FIRST, a.operationId], ['Separate held form', k2.operation_id]]);
      expect(held.receipts.map((r) => r.state)).toEqual(['committed', 'committed']);
      expect(t.issues()).toHaveLength(0);
      expect(t.creates()).toHaveLength(0);
      t.evidence('f2a-candidate-commit.json', { held, issues: t.issues().length, enhancedCreates: t.creates().length });
    });
  });
});

test('F2b: a deleted original offers no Dismiss; ordinary Create stays fenced; the deliberate continuation creates exactly one', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Chapter';
    const url = t.origin + t.newPath(host);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      const a = await commitNative(t, p, url, FIRST, BODY);
      pagesOf(t.ctx.app).deleteNote(a.id);
      const before = graph(t, host);
      expect(before.notes).toEqual([]);
      await openEnhanced(t, url, { content: a.html });
      await expect(t.panel()).toContainText(M.deleted);
      await expect(t.panel()).toContainText(M.explicitChoice);
      await expect(t.action('Dismiss')).toHaveCount(0);
      await continuationAccessible(t);
      await ordinaryCreateSendsNothing(t, host);
      await ordinaryCreateSendsNothing(t, host);
      expect(graph(t, host)).toEqual(before);
      expect(before.receipts.map((r) => [r.operation_id, r.state])).toEqual([[a.operationId, 'committed']]);
      await page.setViewportSize({ width: 375, height: 812 });
      await continuationAccessible(t);
      await t.shot('f2b-deleted-original-narrow.png');
      await page.setViewportSize({ width: 1280, height: 720 });
      await t.action('Create another').click();
      await page.waitForURL(/\/notes\/\d+$/);
      const after = graph(t, host);
      expect(after.notes).toHaveLength(1);
      expect(after.notes[0].identity).not.toBe(a.operationId);
      expect(after.receipts.map((r) => r.state)).toEqual(['committed', 'committed']);
      expect(t.issues()).toHaveLength(1);
      expect(t.creates()).toHaveLength(1);
      t.evidence('f2b-deleted-dismiss.json', { before, fencedGraph: before, afterExplicit: after, issues: t.issues().length, enhancedCreates: t.creates().length });
    });
  });
});

test('F2c: after a managed restore removed the original, the generic not-found keeps the draft fenced until an explicit Create another', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = t.origin + t.newPath(host);
    // Settings → Backups → Create Backup (the pre-A backup).
    await page.goto(`${t.origin}/settings/backups`);
    await page.getByRole('button', { name: 'Create Backup' }).click();
    await page.waitForURL(/notice=backup_created/);
    const restoreLink = page.getByRole('link', { name: 'Restore', exact: true });
    await expect(restoreLink).toHaveCount(1);
    const restoreHref = await restoreLink.getAttribute('href');
    const generationBefore = readCreationGeneration(t.db);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      const a = await commitNative(t, p, url, FIRST, BODY);
      const before = graph(t, host);
      expect(before.receipts.map((r) => r.state)).toEqual(['committed']);
      // Settings → Restore → Restore Database (the supported workflow).
      await page.goto(t.origin + restoreHref);
      await page.getByRole('button', { name: 'Restore Database' }).click();
      await page.waitForURL(/notice=restore_success/);
      const generationAfter = readCreationGeneration(t.db);
      expect(generationAfter).not.toBe(generationBefore);
      const restored = graph(t, host);
      expect(restored).toEqual({ notes: [], receipts: [] });
      const recovery = page.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/creation-operations/recover');
      await openEnhanced(t, url, { content: a.html });
      const response = await recovery;
      const answer = await response.json();
      expect(response.status()).toBe(404);
      expect(answer.creation).toEqual({ disposition: 'not-found' });
      await expect(t.panel()).toBeVisible();
      await expect(t.panel()).toContainText(M.ownerUnavailable);
      await expect(t.viewResult()).toHaveCount(0);
      await expect(t.action('Dismiss')).toHaveCount(0);
      const panelText = await t.panel().textContent();
      expect(panelText).not.toContain(a.operationId);
      await continuationAccessible(t);
      await ordinaryCreateSendsNothing(t, host);
      expect(graph(t, host)).toEqual(restored);
      await t.shot('f2c-original-unavailable-desktop.png', t.createDialog);
      await page.setViewportSize({ width: 375, height: 812 });
      await continuationAccessible(t);
      await t.shot('f2c-original-unavailable-narrow.png');
      await page.setViewportSize({ width: 1280, height: 720 });
      // The user's deliberate choice.
      await t.action('Create another').click();
      await page.waitForURL(/\/notes\/\d+$/);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(1);
      expect(end.notes[0]).toMatchObject({ title: FIRST, content: BODY });
      expect(end.notes[0].identity).not.toBe(a.operationId);
      expect(end.receipts.map((r) => r.state)).toEqual(['committed']);
      expect(t.issues()).toHaveLength(1);
      expect(t.creates()).toHaveLength(1);
      t.evidence('f2c-managed-restore.json', { before, restored, recovery: { status: response.status(), body: answer }, fencedGraph: restored, end, generationRotated: generationAfter !== generationBefore });
    });
  });
});

test('refused Create another keeps ownership; resolving the blocker replays nothing and ordinary Create stays fenced; a new explicit choice creates exactly one', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const host = 'Book';
    const url = t.origin + t.newPath(host);
    await openEnhanced(t, url);
    await withNative(browser, t, async (p) => {
      const a = await commitNative(t, p, url, FIRST, BODY);
      await openEnhanced(t, url, { content: a.html });
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      // K2 is prepared elsewhere after this form's discovery completed.
      await prepareNative(t, p, url, 'Blocking form', 'Blocking');
      const k2 = graph(t, host).receipts.find((r) => r.state === 'issued');
      const refusal = page.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/creation-operations');
      await t.action('Create another').click();
      const refused = await refusal;
      expect(refused.status()).toBe(409);
      expect((await refused.json()).code).toBe('CREATION_UNRESOLVED');
      await expect(t.createDialog).toContainText(M.issuanceUnresolved);
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      await expect(t.panel().locator(`[data-creation-candidate="${k2.operation_id}"]`)).toBeVisible();
      await ordinaryCreateSendsNothing(t, host);
      await t.panel().locator(`[data-creation-action="select:${k2.operation_id}"]`).click();
      await t.action('Cancel original submission').click();
      await expect.poll(() => t.op(k2.operation_id).state).toBe('closed');
      await page.waitForTimeout(300);
      expect(t.issues()).toHaveLength(1);
      await ordinaryCreateSendsNothing(t, host);
      await t.action(BACK).click();
      await expect(t.viewResult()).toHaveAttribute('href', `/notes/${a.id}`);
      await ordinaryCreateSendsNothing(t, host);
      await t.action('Create another').click();
      await page.waitForURL(/\/notes\/\d+$/);
      const end = graph(t, host);
      expect(end.notes).toHaveLength(2);
      expect(end.notes[0].identity).toBe(a.operationId);
      expect(end.receipts.map((r) => r.state)).toEqual(['committed', 'closed', 'committed']);
      expect(t.issues()).toHaveLength(2);
      expect(t.creates()).toHaveLength(1);
      t.evidence('refused-create-another-continuation.json', { end, issues: t.issues().length, enhancedCreates: t.creates().length });
    });
  });
});
