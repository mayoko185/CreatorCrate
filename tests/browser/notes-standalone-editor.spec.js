import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import { closeDatabase, openDatabase, runMigrations } from '../../src/db.js';
import { createServer } from 'node:http';

// Notes Editor WP04A-4: the standalone Notes forms — GET /notes/new (Book and
// Chapter) and GET /notes/:id/edit, the host page with New Page or Edit Page
// rendered open — on the accepted CodeMirror editor, through the production
// build, the real dialog binder, the shared creation controller and the
// server's persistence. With script the standalone form saves in place exactly
// like its hosted dialog (and goes where its native submission goes once
// saved); without script it submits natively under the creation key its
// deliberate native preparation issued (WP04A-F1: an ordinary visit issues
// nothing, and script never closes a rendered ticket). SQLite is read
// directly throughout.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04A4_SHOTS
  ? path.resolve(process.env.NOTES_WP04A4_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-4/screens/', import.meta.url));
const EVIDENCE = process.env.NOTES_WP04A4_EVIDENCE
  ? path.resolve(process.env.NOTES_WP04A4_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-4/sqlite/', import.meta.url));
const MANIFEST = fileURLToPath(new URL('../../dist/client/.vite/manifest.json', import.meta.url));

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";
const SOURCE = '\n\n# Título — 日本語 🌸\n\tTabbed\tline   \ntrailing  \n```js\nfunction f() {\n\tif (x) {\n        return 1;   \n\t}\n}\n```\n<div class="x">kept &amp; literal</div>\n<!-- note -->\n\n';
const M = {
  checkResult: 'Check result',
  retry: 'Retry original submission',
  cancel: 'Cancel original submission',
  reviewNotice: 'Your newer changes are shown here but have not been saved.',
};
const esc = (value) => JSON.stringify(value);
const hex = (value) => Buffer.from(value, 'utf8').toString('hex').toUpperCase();

// WP04B: the retired Toast UI chunks of the production build. None is built
// any more; were one built, none may be requested.
function toastChunks() {
  const manifest = JSON.parse(fs.readFileSync(MANIFEST, 'utf8'));
  return Object.entries(manifest)
    .filter(([key, entry]) => /toast-ui|toastui/.test(key) || /toast-ui|toastui/.test(entry.src || ''))
    .flatMap(([, entry]) => [entry.file, ...(entry.css || [])]);
}

async function withStandalone(page, run, { javaScriptEnabled = true, browser = null } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04a4-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openDatabase(path.join(root, 'test.db'));
  let server;
  let context = null;
  try {
    runMigrations(db, fileURLToPath(new URL('../../migrations', import.meta.url)));
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authState: { csrfPepper },
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
    });
    // WP04A-F1: a genuine native POST /notes can be held before the server
    // admits it (holdNextNativePost), as an original still in flight.
    let gate = null;
    let heldPosts = 0;
    server = createServer((req, res) => {
      if (gate && req.method === 'POST' && req.url === '/notes') {
        const current = gate;
        gate = null;
        heldPosts += 1;
        current.arrive();
        current.wait.then(() => app(req, res));
        return;
      }
      app(req, res);
    }).listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    if (!javaScriptEnabled) {
      context = await browser.newContext({ javaScriptEnabled: false });
      page = await context.newPage();
    }
    const { projectService, bookService, chapterService, noteService } = app.locals;
    const project = projectService.create({ title: 'Alpha Project', status: 'tbd' });
    const other = projectService.create({ title: 'Beta Project', status: 'tbd' });
    const assetId = db.prepare("INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at) VALUES (?, 'alpha-1.png', 'alpha-1.png', 'png', 'image/png', 1, 1, datetime('now')) RETURNING id").get(project.id).id;
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    noteService.createNote({ chapterId: chapter.id, title: 'Existing Chapter Page' });
    noteService.createNote({ bookId: book.id, title: 'Existing Direct Page' });
    const origin = `http://127.0.0.1:${server.address().port}`;

    const errors = [];
    const requests = [];
    const assets = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.origin !== origin) return;
      requests.push({ method: request.method(), path: url.pathname, search: url.search, headers: request.headers(), body: request.postData() });
      if (url.pathname.startsWith('/vite/assets/')) assets.push(url.pathname.slice('/vite/'.length));
    });
    if (javaScriptEnabled) {
      await page.addInitScript(() => {
        window.__policyViolations = [];
        document.addEventListener('securitypolicyviolation', (event) => {
          window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
        });
      });
    }

    const createDialog = page.locator('#note-create-dialog');
    const editDialog = page.locator('#note-edit-dialog');
    const panel = () => createDialog.locator('[data-creation-recovery]');
    const VIEW = (dialogId) => `document.querySelector('#${dialogId} #content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view`;
    const t = {
      holdNextNativePost() {
        let release;
        let arrive;
        const arrived = new Promise((resolve) => { arrive = resolve; });
        const wait = new Promise((resolve) => { release = resolve; });
        gate = { arrive, wait };
        return { arrived, release };
      },
      heldPosts: () => heldPosts,
      app, db, origin, page, project, other, assetId, book, chapter, noteService, requests, assets, errors, createDialog, editDialog, panel,
      action: (name) => panel().getByRole('button', { name, exact: true }),
      link: (name) => panel().getByRole('link', { name, exact: true }),
      feedback: page.locator('[data-dialog-feedback]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      newPath: (host) => (host === 'Chapter' ? `/notes/new?chapterId=${chapter.id}` : `/notes/new?bookId=${book.id}`),
      scope: (host) => (host === 'Chapter' ? `chapter:${chapter.id}` : `book:${book.id}`),
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === '/notes'),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      closes: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations/close'),
      notes: (title) => db.prepare('SELECT * FROM notes WHERE title = ? ORDER BY id').all(title),
      noteCount: () => db.prepare('SELECT COUNT(*) AS n FROM notes').get().n,
      bytes: (id) => db.prepare('SELECT hex(content) AS hex, content FROM notes WHERE id = ?').get(id),
      revisions: (id) => db.prepare('SELECT COUNT(*) AS n FROM note_revisions WHERE note_id = ?').get(id).n,
      projectLinks: (id) => db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(id).map((r) => r.project_id),
      assetLinks: (id) => db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id').all(id).map((r) => r.asset_id),
      identity: (id) => db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(id)?.operation_id ?? null,
      ops: (scope) => db.prepare('SELECT operation_id, state, payload_fingerprint FROM creation_operations WHERE target_scope = ? ORDER BY issued_at, operation_id').all(scope),
      op: (id) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(id),
      bookContents: () => db.prepare('SELECT item_type, item_id, sort_order FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(book.id),
      chapterOrder: () => db.prepare('SELECT id, sort_order FROM notes WHERE chapter_id = ? ORDER BY sort_order').all(chapter.id),
      activity: () => db.prepare("SELECT COUNT(*) AS n FROM application_logs WHERE event = 'note.created'").get().n,
      paste: (dialogId, text) => page.evaluate(({ view, value }) => {
        // eslint-disable-next-line no-new-func
        const cm = new Function(`return ${view}`)();
        cm.focus();
        cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: value }, selection: { anchor: value.length }, userEvent: 'input.paste' });
      }, { view: VIEW(dialogId), value: text }),
      markdown: (dialog) => dialog.locator('[data-notes-editor-form]').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      single: async (dialog) => {
        await expect(dialog.locator('.cm-editor')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-toolbar')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-help')).toHaveCount(1);
        await expect(dialog.locator('.toastui-editor-defaultUI')).toHaveCount(0);
        await expect(dialog.locator('[data-notes-editor-source]')).toBeHidden();
        expect(await page.locator('.cm-editor').count()).toBe(1);
      },
      noToast: () => {
        const toast = new Set(toastChunks());
        expect([...toast]).toEqual([]);
        expect(assets.filter((asset) => toast.has(asset) || /toastui|toast-ui|esm-[^/]+\.js$/.test(asset))).toEqual([]);
      },
      chooseProject: async (dialog, id) => {
        const dropdown = dialog.locator('#note-projects-form');
        if (!await dropdown.evaluate((node) => node.open)) await dropdown.locator('summary').click();
        await dropdown.locator(`input[value="${id}"]`).check();
        await dropdown.locator('summary').click();
      },
      chooseAsset: async (dialog, id) => {
        const dropdown = dialog.locator('#note-assets-form');
        await expect(dialog.locator('[data-note-assets]')).toBeVisible();
        if (!await dropdown.evaluate((node) => node.open)) await dropdown.locator('summary').click();
        await dropdown.locator(`input[value="${id}"]`).check();
        await dropdown.locator('summary').click();
      },
      // The next creation POST reaches the server and commits; its answer is lost.
      loseResponse: () => page.route((url) => url.pathname === '/notes', async (route) => {
        if (route.request().method() !== 'POST') return route.fallback();
        await route.fetch();
        return route.abort('connectionreset');
      }, { times: 1 }),
      // The next creation POST never reaches the server.
      loseRequest: () => page.route((url) => url.pathname === '/notes', (route) => (route.request().method() === 'POST'
        ? route.abort('connectionreset')
        : route.fallback()), { times: 1 }),
      violations: () => (javaScriptEnabled ? page.evaluate(() => window.__policyViolations) : Promise.resolve([])),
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
    await context?.close();
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

// Waits until discovery ran. WP04A-F1: an ordinary visit carries no native
// ticket, so nothing is issued for it and script never closes anything.
async function settled(t, host) {
  await expect.poll(() => t.requests.filter((r) => r.method === 'GET' && r.path === '/creation-operations').length).toBeGreaterThan(0);
  expect(t.closes()).toHaveLength(0);
  expect(t.ops(t.scope(host)).filter((op) => op.state === 'issued')).toHaveLength(0);
}
// WP04A-F1: without script, Create on an ordinary form prepares it first.
async function nativePrepare(p) {
  await p.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(p.locator('[data-native-creation-notice]')).toBeVisible();
}

// ── A, D, G: standalone New Page ────────────────────────────────────────────
for (const host of ['Book', 'Chapter']) {
  test(`A/D/G: ${host} standalone New Page — one CodeMirror, no native key issued or closed, exact source, placement, connections, then the Page`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await withStandalone(page, async (t) => {
      const direct = await page.goto(t.origin + t.newPath(host));
      expect(direct.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
      expect(direct.headers()['cache-control']).toBe('no-store');
      await expect(t.createDialog).toBeVisible();
      await t.single(t.createDialog);
      const form = t.createDialog.locator('#note-form');
      expect(await form.getAttribute('data-creation-scope')).toBe(t.scope(host));
      expect(await form.getAttribute('data-notes-standalone')).toBe('');
      // WP04A-F1: the visit issued nothing; script closes nothing and the
      // native preparation target is gone from Create.
      await settled(t, host);
      await expect(form.locator('input[name="_creationOperation"]')).toHaveCount(0);
      expect(t.ops(t.scope(host))).toEqual([]);
      await expect(t.createDialog.locator('[data-native-creation-prepare], [formaction]')).toHaveCount(0);
      t.noToast();

      await t.createDialog.locator('[name="title"]').fill(`${host} Standalone`);
      await t.paste('note-create-dialog', SOURCE);
      await t.chooseProject(t.createDialog, t.project.id);
      await t.chooseAsset(t.createDialog, t.assetId);
      expect(esc(await t.markdown(t.createDialog))).toBe(esc(SOURCE));
      await t.shot(`a-${host.toLowerCase()}-standalone-new.png`, t.createDialog);
      const before = t.noteCount();
      const activityBefore = t.activity();
      await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
      await page.waitForURL(/\/notes\/\d+$/);
      const [created] = t.notes(`${host} Standalone`);
      expect(new URL(page.url()).pathname).toBe(`/notes/${created.id}`);
      expect(t.noteCount()).toBe(before + 1);
      expect(t.creates()).toHaveLength(1);
      const sent = new URLSearchParams(t.creates()[0].body);
      expect(sent.get('content')).toBe(SOURCE);
      expect(sent.has('_creationOperation')).toBe(false);
      expect(t.creates()[0].headers['idempotency-key']).toMatch(/^cco1\./);
      expect(t.issues()).toHaveLength(1);
      expect(t.bytes(created.id).hex).toBe(hex(SOURCE));
      expect(t.projectLinks(created.id)).toEqual([t.project.id]);
      expect(t.assetLinks(created.id)).toEqual([t.assetId]);
      const operationId = t.identity(created.id);
      expect(t.op(operationId)).toMatchObject({ state: 'committed', target_scope: t.scope(host) });
      expect(t.ops(t.scope(host))).toHaveLength(1);
      expect(t.closes()).toHaveLength(0);
      expect(t.revisions(created.id)).toBe(0);
      expect(t.activity()).toBe(activityBefore + 1);
      if (host === 'Chapter') {
        expect(created.chapter_id).toBe(t.chapter.id);
        expect(t.chapterOrder().at(-1).id).toBe(created.id);
      } else {
        expect(created.chapter_id).toBeNull();
        expect(t.bookContents().at(-1)).toMatchObject({ item_type: 'page', item_id: created.id });
      }
      await expect(page.locator('.notes-content')).toContainText('kept & literal');
      t.evidence(`a-${host.toLowerCase()}-create.json`, {
        note: created, hex: t.bytes(created.id).hex, operation: t.op(operationId), scopeOperations: t.ops(t.scope(host)),
        bookContents: t.bookContents(), chapterOrder: t.chapterOrder(), projects: t.projectLinks(created.id), assets: t.assetLinks(created.id),
      });
    });
  });
}

// ── B: standalone Edit Page ─────────────────────────────────────────────────
test('B: standalone Edit Page — untouched legacy endings kept; title, Connections, LF replacement and empty body saved as updates', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const stored = 'Legacy\r\nmixed\rendings\n\r\n\tkept  \r\n';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Legacy Page', content: stored });
    const open = async () => {
      await page.goto(`${t.origin}/notes/${note.id}/edit`);
      await expect(t.editDialog).toBeVisible();
      await t.single(t.editDialog);
    };
    const save = async () => {
      await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
      await expect(t.editDialog).toBeHidden();
      await expect.poll(() => new URL(page.url()).pathname).toBe(`/notes/${note.id}`);
    };
    const saves = () => t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${note.id}`);
    await open();
    expect(esc(await t.markdown(t.editDialog))).toBe(esc(stored.replace(/\r\n?/g, '\n')));
    t.noToast();
    await t.shot('b-standalone-edit.png', t.editDialog);

    // Title only: the body is not sent, its bytes are kept.
    await t.editDialog.locator('[name="title"]').fill('Legacy Page renamed');
    await save();
    expect(new URLSearchParams(saves().at(-1).body).has('content')).toBe(false);
    expect(t.bytes(note.id).hex).toBe(hex(stored));
    expect(t.revisions(note.id)).toBe(1);
    await expect(page.locator('h1')).toContainText('Legacy Page renamed');

    // Connections only.
    await open();
    await t.chooseProject(t.editDialog, t.other.id);
    await save();
    expect(new URLSearchParams(saves().at(-1).body).has('content')).toBe(false);
    expect(t.bytes(note.id).hex).toBe(hex(stored));
    expect(t.projectLinks(note.id)).toEqual([t.other.id]);
    expect(t.revisions(note.id)).toBe(2);

    // Explicit LF replacement of the same text: a change, sent exactly.
    await open();
    const lf = stored.replace(/\r\n?/g, '\n');
    await t.paste('note-edit-dialog', `${lf}added\n`);
    await save();
    expect(new URLSearchParams(saves().at(-1).body).get('content')).toBe(`${lf}added\n`);
    expect(t.bytes(note.id).hex).toBe(hex(`${lf}added\n`));
    expect(t.revisions(note.id)).toBe(3);

    // Explicit empty body.
    await open();
    await t.paste('note-edit-dialog', '');
    await save();
    expect(new URLSearchParams(saves().at(-1).body).get('content')).toBe('');
    expect(t.bytes(note.id).content).toBe('');
    expect(t.revisions(note.id)).toBe(4);
    expect(t.creates()).toHaveLength(0);
    expect(t.issues()).toHaveLength(0);
    expect(t.db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(0);
    expect(t.notes('Legacy Page renamed')).toHaveLength(1);
    t.evidence('b-edit.json', { noteId: note.id, revisions: t.revisions(note.id), projects: t.projectLinks(note.id), saves: saves().map((r) => r.body) });
  });
});

// ── C: validation ───────────────────────────────────────────────────────────
test('C: a refused standalone creation keeps CodeMirror and the draft; the corrected one creates exactly once', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    await page.goto(t.origin + t.newPath('Chapter'));
    await settled(t, 'Chapter');
    await t.createDialog.locator('[name="title"]').fill('   ');
    await t.paste('note-create-dialog', SOURCE);
    await t.chooseProject(t.createDialog, t.project.id);
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.createDialog.locator('[data-dialog-error]')).toBeVisible();
    await expect(t.createDialog).toContainText('Title is required.');
    await t.single(t.createDialog);
    expect(esc(await t.markdown(t.createDialog))).toBe(esc(SOURCE));
    await expect(t.createDialog.locator(`#note-projects-form input[value="${t.project.id}"]`)).toBeChecked();
    expect(new URL(page.url()).pathname).toBe('/notes/new');
    await t.shot('c-validation.png', t.createDialog);
    expect(t.noteCount()).toBe(2);

    await t.createDialog.locator('[name="title"]').fill('Corrected');
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    const [created] = t.notes('Corrected');
    expect(t.bytes(created.id).hex).toBe(hex(SOURCE));
    expect(t.noteCount()).toBe(3);
    expect(t.creates()).toHaveLength(2);
    const keys = t.creates().map((r) => r.headers['idempotency-key']);
    expect(new Set(keys).size).toBe(2);
    // WP04A-F1: the visit issued no native key, so there is no closed row.
    expect(t.ops(t.scope('Chapter')).map((op) => op.state).sort()).toEqual(['committed', 'rejected']);
  });
});

// ── E: enhanced recovery ────────────────────────────────────────────────────
test('E: a lost answer after commit — Check result reads it (no second POST) and goes to the Page; a request that never arrived is retried exactly', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    await page.goto(t.origin + t.newPath('Book'));
    await settled(t, 'Book');
    await t.createDialog.locator('[name="title"]').fill('Lost Answer');
    await t.paste('note-create-dialog', 'Exact\n\tbody  \n');
    await t.loseResponse();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.action(M.checkResult)).toBeVisible();
    await expect(t.action(M.retry)).toBeVisible();
    await expect(t.action(M.cancel)).toBeVisible();
    expect(t.notes('Lost Answer')).toHaveLength(1);
    await t.shot('e-lost-answer.png', t.createDialog);
    const posts = t.creates().length;
    await t.action(M.checkResult).click();
    await page.waitForURL(/\/notes\/\d+$/);
    expect(t.creates()).toHaveLength(posts);
    const [created] = t.notes('Lost Answer');
    expect(new URL(page.url()).pathname).toBe(`/notes/${created.id}`);
    expect(t.bytes(created.id).content).toBe('Exact\n\tbody  \n');

    await page.goto(t.origin + t.newPath('Book'));
    await settled(t, 'Book');
    await t.createDialog.locator('[name="title"]').fill('Never Arrived');
    await t.paste('note-create-dialog', 'Second\n');
    await t.loseRequest();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.action(M.retry)).toBeVisible();
    expect(t.notes('Never Arrived')).toHaveLength(0);
    const original = t.creates().at(-1);
    await t.action(M.retry).click();
    await page.waitForURL(/\/notes\/\d+$/);
    const retried = t.creates().at(-1);
    expect(retried.headers['idempotency-key']).toBe(original.headers['idempotency-key']);
    expect(retried.body.replace(/(^|&)_csrf=[^&]*/, '')).toBe(original.body.replace(/(^|&)_csrf=[^&]*/, ''));
    expect(t.notes('Never Arrived')).toHaveLength(1);
    // Two seeded Pages, then each of the two creations once.
    expect(t.activity()).toBe(4);
  });
});

test('E: a changed draft beside a committed original — Review changes saves it to that Page through Edit Page; no second Page', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    await page.goto(t.origin + t.newPath('Chapter'));
    await settled(t, 'Chapter');
    await t.createDialog.locator('[name="title"]').fill('Original A');
    await t.paste('note-create-dialog', 'Body A\n');
    await t.loseResponse();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.action(M.checkResult)).toBeVisible();
    await t.createDialog.locator('[name="title"]').fill('Newer B');
    await t.paste('note-create-dialog', 'Body B\n\tnewer  \n');
    const [original] = t.notes('Original A');
    t.db.prepare('INSERT INTO note_projects (note_id, project_id) VALUES (?, ?)').run(original.id, t.other.id);
    await t.action(M.checkResult).click();
    await expect(t.action('Review changes')).toBeVisible();
    await expect(t.link('View result')).toHaveAttribute('href', `/notes/${original.id}`);
    expect(new URL(page.url()).pathname).toBe('/notes/new');
    await t.action('Review changes').click();
    await expect(t.editDialog).toBeVisible();
    await expect(t.editDialog.locator('[data-note-creation-review-notice]')).toContainText(M.reviewNotice);
    await expect(t.editDialog.locator('[name="title"]')).toHaveValue('Newer B');
    expect(esc(await t.markdown(t.editDialog))).toBe(esc('Body B\n\tnewer  \n'));
    await expect(t.editDialog.locator(`#note-projects-form input[value="${t.other.id}"]`)).toBeChecked();
    expect(t.revisions(original.id)).toBe(0);
    await t.shot('e-review-changes.png', t.editDialog);
    await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(t.editDialog).toBeHidden();
    const [saved] = t.notes('Newer B');
    expect(saved.id).toBe(original.id);
    expect(saved.content).toBe('Body B\n\tnewer  \n');
    expect(saved.chapter_id).toBe(t.chapter.id);
    expect(t.projectLinks(original.id)).toEqual([t.other.id]);
    expect(t.revisions(original.id)).toBe(1);
    expect(t.notes('Original A')).toHaveLength(0);
    expect(t.creates()).toHaveLength(1);
    t.evidence('e-review.json', { note: saved, revisions: t.revisions(original.id), identity: t.identity(original.id) });
  });
});

// WP04A-F2 (A4-F4): the standalone Review changes flow ends where a standalone
// Save does, at the original Page's own address, and only after that explicit
// Save is acknowledged: the handoff (recovery, Review changes, the receiving
// read, the acquired draft, the released session), a failed handoff, a failed
// Save and an explicit Move from the receiving dialog all stay on /notes/new.
test('WP04A-F2 I–N: standalone Review changes — no navigation until the explicit Save, then the original Page’s URL; failures keep B', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const otherBook = t.app.locals.bookService.createBook({ title: 'Elsewhere' });
    await page.goto(t.origin + t.newPath('Chapter'));
    await settled(t, 'Chapter');
    const navigations = [];
    page.on('framenavigated', (frame) => { if (frame === page.mainFrame()) navigations.push(new URL(frame.url()).pathname); });
    await t.createDialog.locator('[name="title"]').fill('Original A');
    await t.paste('note-create-dialog', 'Body A\n');
    await t.loseResponse();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.action(M.checkResult)).toBeVisible();
    const draftB = '\nBody B\n\tnewer  \n';
    await t.createDialog.locator('[name="title"]').fill('Newer B');
    await t.paste('note-create-dialog', draftB);
    const [original] = t.notes('Original A');
    await t.action(M.checkResult).click();
    await expect(t.action('Review changes')).toBeVisible();

    // K: the receiving read fails once: B stays in the source, retryable.
    await page.route((url) => url.pathname === `/notes/${original.id}`, (route) => (route.request().method() === 'GET'
      ? route.abort('connectionreset') : route.fallback()), { times: 1 });
    await t.action('Review changes').click();
    await expect(t.createDialog).toBeVisible();
    await expect(t.action('Review changes')).toBeVisible();
    await expect(t.createDialog.locator('[name="title"]')).toHaveValue('Newer B');
    expect(esc(await t.markdown(t.createDialog))).toBe(esc(draftB));
    expect(t.bytes(original.id).content).toBe('Body A\n');

    // I: the handoff itself navigates nowhere and writes nothing.
    await t.action('Review changes').click();
    await expect(t.editDialog).toBeVisible();
    await expect(t.editDialog.locator('[data-note-creation-review-notice]')).toContainText(M.reviewNotice);
    expect(esc(await t.markdown(t.editDialog))).toBe(esc(draftB));
    await page.waitForTimeout(200);
    expect(navigations).toEqual([]);
    expect(new URL(page.url()).pathname).toBe('/notes/new');
    expect(t.revisions(original.id)).toBe(0);
    expect(t.bytes(original.id).content).toBe('Body A\n');

    // L: a failed Save keeps the receiving draft and goes nowhere.
    await page.route((url) => url.pathname === `/notes/${original.id}`, (route) => (route.request().method() === 'POST'
      ? route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ status: 'error', code: 'PAGE_OPERATION_FAILED', message: 'The Page could not be saved.' }) })
      : route.fallback()), { times: 1 });
    await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(t.editDialog).toContainText('The Page could not be saved.');
    await expect(t.editDialog).toBeVisible();
    await expect(t.editDialog.locator('[name="title"]')).toHaveValue('Newer B');
    expect(esc(await t.markdown(t.editDialog))).toBe(esc(draftB));
    expect(navigations).toEqual([]);
    expect(t.revisions(original.id)).toBe(0);

    // M: placement changes only by an explicit Move, which stays in place.
    await t.editDialog.locator('.notes-workspace-disclosure--move > summary').click();
    await t.editDialog.locator('#note-move-target').evaluate((select, value) => { select.value = value; }, `book:${otherBook.id}`);
    await t.editDialog.locator('button[form="note-move-form"]').click();
    await expect(t.editDialog.locator('[data-dialog-move-notice]')).toContainText('Your unsaved edits are still here.');
    await expect(t.confirmation).toBeHidden();
    expect(navigations).toEqual([]);
    expect(t.db.prepare('SELECT book_id, chapter_id, title, content FROM notes WHERE id = ?').get(original.id))
      .toEqual({ book_id: otherBook.id, chapter_id: null, title: 'Original A', content: 'Body A\n' });
    expect(t.revisions(original.id)).toBe(0);
    expect(esc(await t.markdown(t.editDialog))).toBe(esc(draftB));

    // J: the explicit Save, then the original Page's canonical address.
    await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
    await page.waitForURL(new RegExp(`/notes/${original.id}$`));
    expect(navigations).toEqual([`/notes/${original.id}`]);
    const saved = t.db.prepare('SELECT * FROM notes WHERE id = ?').get(original.id);
    expect(saved).toMatchObject({ title: 'Newer B', content: draftB, book_id: otherBook.id, chapter_id: null });
    expect(t.bytes(original.id).hex).toBe(hex(draftB));
    expect(t.revisions(original.id)).toBe(1);
    expect(t.notes('Original A')).toHaveLength(0);
    expect(t.creates()).toHaveLength(1);
    expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${original.id}`)).toHaveLength(2);
    await expect(page.locator('#note-edit-dialog [name="title"]')).toHaveValue('Newer B');
    const noteTotal = t.noteCount();

    // N: Back and reload create nothing and update nothing.
    await page.goBack();
    await expect(page).toHaveURL(/\/notes\/new\?chapterId=/);
    await page.waitForTimeout(300);
    await page.reload();
    await expect(t.createDialog).toBeVisible();
    await expect(t.createDialog.locator('[name="title"]')).toHaveValue('');
    await page.goForward();
    await page.waitForURL(new RegExp(`/notes/${original.id}$`));
    await page.reload();
    await expect(page.locator('#note-edit-dialog [name="title"]')).toHaveValue('Newer B');
    expect(t.creates()).toHaveLength(1);
    expect(t.noteCount()).toBe(noteTotal);
    expect(t.revisions(original.id)).toBe(1);
    expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${original.id}`)).toHaveLength(2);
    t.evidence('wp04a-f2-review-save.json', {
      note: saved, hex: t.bytes(original.id).hex, revisions: t.revisions(original.id), identity: t.identity(original.id),
      navigations, notes: noteTotal, ops: t.ops(t.scope('Chapter')),
    });
  });
});

// WP04A-F2 (A4-F3): without script, the textarea keeps every leading blank
// line, so an untouched Save keeps the stored bytes and a deliberate edit of
// leading lines (or emptying a newline-only body) is saved as sent.
test('WP04A-F2 A4-F3: without script — unchanged bodies keep their bytes; leading-line and empty edits are saved', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const p = t.page;
    const cases = [
      { label: 'A CRLF untouched', stored: 'one\r\ntwo\r\n', edit: null, expected: 'one\r\ntwo\r\n', revisions: 0 },
      { label: 'A lone CR untouched', stored: 'one\rtwo', edit: null, expected: 'one\rtwo', revisions: 0 },
      { label: 'A mixed untouched', stored: '\r\nalpha\rbeta\n\tline  \r\n\r\n', edit: null, expected: '\r\nalpha\rbeta\n\tline  \r\n\r\n', revisions: 0 },
      { label: 'A leading untouched', stored: '\n\nbody', edit: null, expected: '\n\nbody', revisions: 0 },
      { label: 'A newline-only untouched', stored: '\n', edit: null, expected: '\n', revisions: 0 },
      { label: 'A empty untouched', stored: '', edit: null, expected: '', revisions: 0 },
      { label: 'B title only', stored: '\nbody\n\n', edit: null, title: 'Renamed', expected: '\nbody\n\n', revisions: 1 },
      { label: 'D sole leading line removed', stored: '\nbody', edit: 'body', expected: 'body', revisions: 1 },
      { label: 'E one of two leading lines removed', stored: '\n\nbody', edit: '\nbody', expected: '\r\nbody', revisions: 1 },
      { label: 'F newline-only emptied', stored: '\n', edit: '', expected: '', revisions: 1 },
      { label: 'G leading line added', stored: 'body', edit: '\nbody', expected: '\r\nbody', revisions: 1 },
      { label: 'H trailing lines removed', stored: 'body\n\n\n', edit: 'body', expected: 'body', revisions: 1 },
      { label: 'I replaced', stored: '\tx  \n', edit: 'new\nbody', expected: 'new\r\nbody', revisions: 1 },
    ];
    const results = [];
    for (const c of cases) {
      const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Native', content: c.stored, projectIds: [t.project.id] });
      await p.goto(`${t.origin}/notes/${note.id}/edit`);
      const textarea = p.locator('#note-edit-dialog textarea[name="content"]');
      // The parsed textarea holds the whole stored body (line endings as LF).
      expect(esc(await textarea.inputValue())).toBe(esc(c.stored.replace(/\r\n?/g, '\n')));
      if (c.edit !== null) await textarea.fill(c.edit);
      if (c.title) await p.locator('#note-edit-dialog [name="title"]').fill(c.title);
      await p.locator('#note-edit-dialog').getByRole('button', { name: 'Save', exact: true }).click();
      await p.waitForURL(new RegExp(`/notes/${note.id}$`));
      const after = t.bytes(note.id);
      results.push({ label: c.label, stored: c.stored, entered: c.edit, final: after, revisions: t.revisions(note.id), projects: t.projectLinks(note.id) });
      expect(esc(after.content), c.label).toBe(esc(c.expected));
      expect(t.revisions(note.id), c.label).toBe(c.revisions);
      expect(t.projectLinks(note.id), c.label).toEqual([t.project.id]);
    }
    t.evidence('wp04a-f2-native-blank-lines.json', { results });
  }, { javaScriptEnabled: false, browser });
});

// WP04A-F2 (A4-F4): the direct Edit's Move destination, hosted by the
// standalone form itself (page-move-dialog-flow.spec.js covers the rest).
test('WP04A-F2 B/C: standalone Edit Save reaches the canonical Page URL; a direct Move reaches the destination Book', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Direct', content: 'body\n' });
    await page.goto(`${t.origin}/notes/${note.id}/edit`);
    await expect(t.editDialog.locator('.cm-content')).toBeVisible();
    await t.editDialog.locator('[name="title"]').fill('Direct saved');
    await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(t.editDialog).toBeHidden();
    await expect(page).toHaveURL(new RegExp(`/notes/${note.id}$`));
    await page.goto(`${t.origin}/notes/${note.id}/edit`);
    await expect(t.editDialog.locator('.cm-content')).toBeVisible();
    await t.editDialog.locator('.notes-workspace-disclosure--move > summary').click();
    await t.editDialog.locator('#note-move-target').evaluate((select, value) => { select.value = value; }, `book:${t.book.id}`);
    await t.editDialog.locator('button[form="note-move-form"]').click();
    await expect(page).toHaveURL(new RegExp(`/notes/books/${t.book.id}$`));
    expect(t.db.prepare('SELECT book_id, chapter_id, title, content FROM notes WHERE id = ?').get(note.id))
      .toEqual({ book_id: t.book.id, chapter_id: null, title: 'Direct saved', content: 'body\n' });
    expect(t.revisions(note.id)).toBe(1);
    expect(t.creates()).toHaveLength(0);
  });
});

test('E: after a reload the original is recovered from this browser; Cancel original fences it, then a new intentional creation', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    await page.goto(t.origin + t.newPath('Book'));
    await settled(t, 'Book');
    await t.createDialog.locator('[name="title"]').fill('Before Reload');
    await t.paste('note-create-dialog', 'R\n');
    await t.loseRequest();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.action(M.checkResult)).toBeVisible();
    const key = t.creates().at(-1).headers['idempotency-key'];
    await page.reload();
    await expect(t.createDialog).toBeVisible();
    await expect(t.action(M.checkResult)).toBeVisible();
    await expect(t.action(M.cancel)).toBeVisible();
    await t.createDialog.locator('[name="title"]').fill('After Reload');
    await t.paste('note-create-dialog', 'New\n');
    const posts = t.creates().length;
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(t.panel()).toBeVisible();
    expect(t.creates()).toHaveLength(posts);
    await t.action(M.cancel).click();
    await expect(t.panel()).toContainText('cancelled');
    const cancelled = t.ops(t.scope('Book')).filter((op) => op.state === 'closed');
    // WP04A-F1: only the user's Cancel closes anything (no startup Close).
    expect(cancelled).toHaveLength(1);
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    expect(t.notes('After Reload')).toHaveLength(1);
    expect(t.notes('Before Reload')).toHaveLength(0);
    expect(t.creates().at(-1).headers['idempotency-key']).not.toBe(key);
  });
});

test('E: an unsent form elsewhere is offered and fences Create until resolved; a failed discovery refuses', async ({ page, browser }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    // A second, script-less render elsewhere left its key unused.
    const cookies = await page.context().cookies();
    const other = await browser.newContext({ javaScriptEnabled: false });
    await other.addCookies(cookies.length ? cookies : []);
    const otherPage = await other.newPage();
    await page.goto(t.origin + t.newPath('Chapter'));
    await settled(t, 'Chapter');
    await other.addCookies(await page.context().cookies());
    await otherPage.goto(t.origin + t.newPath('Chapter'));
    await nativePrepare(otherPage);
    await expect.poll(() => t.ops(t.scope('Chapter')).filter((op) => op.state === 'issued').length).toBe(1);
    await other.close();

    await page.route((url) => url.pathname === '/creation-operations' , (route) => (route.request().method() === 'GET'
      ? route.abort('connectionreset') : route.fallback()), { times: 1 });
    await page.reload();
    await expect(t.action('Check for earlier submissions')).toBeVisible();
    await t.createDialog.locator('[name="title"]').fill('Fenced');
    const posts = t.creates().length;
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    expect(t.creates()).toHaveLength(posts);
    await t.action('Check for earlier submissions').click();
    await expect(t.panel()).toContainText('not confirmed');
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    expect(t.creates()).toHaveLength(posts);
    await t.shot('e-offered-candidate.png', t.createDialog);
    await t.panel().locator('[data-creation-action^="select:"]').first().click();
    await t.action(M.cancel).click();
    await expect.poll(() => t.ops(t.scope('Chapter')).filter((op) => op.state === 'issued').length).toBe(0);
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    expect(t.notes('Fenced')).toHaveLength(1);
  });
});

// ── F: no script ────────────────────────────────────────────────────────────
test('F: without script — keyed native creation, replay on resubmission, validation correction, and no unkeyed creation', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const p = t.page;
    await p.goto(t.origin + t.newPath('Book'));
    // WP04A-F1: an ordinary visit has no key; Create prepares the form.
    await expect(p.locator('input[name="_creationOperation"]')).toHaveCount(0);
    await expect(p.locator('[data-native-creation-unprepared]')).toBeVisible();
    expect(t.ops(t.scope('Book'))).toEqual([]);
    await nativePrepare(p);
    await expect(p.locator('[data-native-creation-notice]')).toContainText('This form is ready to create the Page.');
    const ticket = await p.locator('input[name="_creationOperation"]').getAttribute('value');
    expect(ticket).toMatch(/^cco1\./);
    expect(await p.locator('input[name="_creationOperation"]').getAttribute('data-native-creation-ticket')).toBe('fresh');
    await expect(p.locator('#content')).toBeVisible();
    // Validation: the draft comes back with its message and a fresh key.
    await p.locator('#note-create-title').fill('');
    await p.locator('#content').fill('\n\nNative  draft\n\tTabbed\n');
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(p.locator('#note-create-dialog')).toContainText('Title is required.');
    expect(await p.locator('#content').inputValue()).toBe('\n\nNative  draft\n\tTabbed\n');
    const fresh = await p.locator('input[name="_creationOperation"]').getAttribute('value');
    expect(fresh).not.toBe(ticket);
    await t.shot('f-native-validation.png', p);
    await p.locator('#note-create-title').fill('Native Page');
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    await p.waitForURL(/\/notes\/\d+$/);
    const [created] = t.notes('Native Page');
    // What the browser's own form encoding sent: CR LF line endings.
    expect(t.bytes(created.id).content).toBe('\r\n\r\nNative  draft\r\n\tTabbed\r\n');
    expect(t.identity(created.id)).toBeTruthy();
    // Back and resubmit: the same Page.
    const replay = await p.request.post(`${t.origin}/notes`, {
      form: { _csrf: await (await p.request.get(t.origin + t.newPath('Book'))).text().then((html) => html.match(/name="_csrf" value="([^"]+)"/)[1]),
        _creationOperation: fresh, bookId: String(t.book.id), title: 'Native Page', content: '\r\n\r\nNative  draft\r\n\tTabbed\r\n' },
      maxRedirects: 0,
    });
    expect(replay.status()).toBe(303);
    expect(replay.headers().location).toBe(`/notes/${created.id}`);
    expect(t.notes('Native Page')).toHaveLength(1);
    // An unkeyed request creates nothing.
    const csrf = (await (await p.request.get(t.origin + t.newPath('Book'))).text()).match(/name="_csrf" value="([^"]+)"/)[1];
    const unkeyed = await p.request.post(`${t.origin}/notes`, { form: { _csrf: csrf, bookId: String(t.book.id), title: 'Unkeyed', content: 'x' }, maxRedirects: 0 });
    expect(unkeyed.status()).toBe(428);
    expect(t.notes('Unkeyed')).toHaveLength(0);
    t.evidence('f-native.json', { note: created, hex: t.bytes(created.id).hex, operation: t.op(t.identity(created.id)) });
  }, { javaScriptEnabled: false, browser });
});

test('F: without script — a lost answer is found on Submissions; a bound original is verified; an unbound one is refused; Close then new creation', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const p = t.page;
    // Lost redirect: the Page was created, the browser never saw the answer.
    await p.goto(t.origin + t.newPath('Book'));
    await nativePrepare(p);
    await p.route((url) => url.pathname === '/notes', async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await route.fetch({ maxRedirects: 0 });
      return route.abort('connectionreset');
    }, { times: 1 });
    await p.locator('#note-create-title').fill('Lost Redirect');
    await p.locator('#content').fill('L');
    await p.getByRole('button', { name: 'Create', exact: true }).click().catch(() => {});
    await expect.poll(() => t.notes('Lost Redirect').length).toBe(1);
    // The browser shows its own network error page for the lost answer.
    await p.waitForURL((url) => url.protocol === 'chrome-error:').catch(() => {});
    const recovery = `/creation-operations/recovery?operationType=notes.page.create&scope=${encodeURIComponent(t.scope('Book'))}`;
    await p.goto(t.origin + recovery);
    await expect(p.locator('body')).toContainText('Created');
    await expect(p.locator(`a[href="/notes/${t.notes('Lost Redirect')[0].id}"]`).first()).toBeVisible();

    // A bound (accepted) original: its execution rolled back.
    t.db.exec("CREATE TEMP TRIGGER wp04a4_browser_fail BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'injected'); END");
    await p.goto(t.origin + t.newPath('Book'));
    await nativePrepare(p);
    await p.locator('#note-create-title').fill('Bound Original');
    await p.locator('#content').fill('Bound body');
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    await expect(p.locator('#note-create-dialog')).toContainText('Create again to retry the same submission.');
    t.db.exec('DROP TRIGGER temp.wp04a4_browser_fail');
    // A new form is fenced; Submissions resumes the original for verification.
    await p.goto(t.origin + t.newPath('Book'));
    await nativePrepare(p);
    await expect(p.locator('[data-native-creation-notice]')).toContainText('An earlier New Page submission here is not resolved yet');
    await expect(p.locator('input[name="_creationOperation"]')).toHaveCount(0);
    await t.shot('f-native-fence.png', p);
    await p.locator('[data-native-creation-recovery]').click();
    await p.locator('a[href*="resumeOperation="]').first().click();
    await expect(p.getByRole('button', { name: 'Verify and create', exact: true })).toBeVisible();
    expect(await p.locator('input[name="_creationOperation"]').getAttribute('value')).toMatch(/^ccr1\./);
    await t.shot('f-native-verify.png', p);
    await p.locator('#note-create-title').fill('Bound Original');
    await p.locator('#content').fill('Bound body');
    await p.getByRole('button', { name: 'Verify and create', exact: true }).click();
    await p.waitForURL(/\/notes\/\d+$/);
    expect(t.notes('Bound Original')).toHaveLength(1);

    // An unbound (unused) earlier form cannot be resumed; Close, then a new one.
    await p.goto(t.origin + t.newPath('Book'));
    await nativePrepare(p);
    const unused = t.ops(t.scope('Book')).filter((op) => op.state === 'issued').at(-1);
    await p.goto(`${t.origin}/notes/new?bookId=${t.book.id}&resumeOperation=${unused.operation_id}`);
    await expect(p.locator('[data-native-creation-notice]')).toContainText('The original submission may still complete.');
    await expect(p.locator('input[name="_creationOperation"]')).toHaveCount(0);
    await p.goto(t.origin + recovery);
    await p.locator(`form:has(input[name="operationId"][value="${unused.operation_id}"]) button[type="submit"]`).click();
    await expect.poll(() => t.op(unused.operation_id).state).toBe('closed');
    await p.goto(t.origin + t.newPath('Book'));
    await p.locator('#note-create-title').fill('Intentional');
    await p.locator('#content').fill('I');
    await nativePrepare(p);
    expect(await p.locator('#content').inputValue()).toBe('I');
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    await p.waitForURL(/\/notes\/\d+$/);
    expect(t.notes('Intentional')).toHaveLength(1);
    expect(t.notes('Lost Redirect')).toHaveLength(1);
  }, { javaScriptEnabled: false, browser });
});

// ── WP04A-F1: native creation ownership and ticket handoff ──────────────────
// A4-F1: a native preparation never issues beside an original that may still
// be in flight. A4-F2: a rendered ticket is no authority to close anything.
const graphOf = (t, scope) => ({
  notes: t.db.prepare("SELECT id, book_id, chapter_id, title, hex(content) AS hex FROM notes WHERE title NOT LIKE 'Existing %' ORDER BY id").all(),
  receipts: t.ops(scope),
  links: t.db.prepare('SELECT note_id, operation_id FROM note_creation_operations ORDER BY note_id').all(),
  placement: t.bookContents(),
  chapterOrder: t.chapterOrder(),
});

for (const host of ['Book', 'Chapter']) {
  test(`WP04A-F1 A4-F1: ${host} held native original — a reopened form issues no K2 and cannot create B; releasing A creates exactly A`, async ({ page, browser }) => {
    await withStandalone(page, async (t) => {
      const p = t.page;
      await p.goto(t.origin + t.newPath(host));
      await p.locator('#note-create-title').fill('Held A');
      await p.locator('#content').fill('First version');
      await nativePrepare(p);
      const k1 = await p.locator('input[name="_creationOperation"]').getAttribute('value');
      expect(k1).toMatch(/^cco1\./);
      const [original] = t.ops(t.scope(host));
      const held = t.holdNextNativePost();
      const navigation = p.getByRole('button', { name: 'Create', exact: true }).click();
      await held.arrived;

      // Reopen New Page for the same parent while A is held.
      const p2 = await p.context().newPage();
      await p2.goto(t.origin + t.newPath(host));
      await p2.locator('#note-create-title').fill('Retry draft B');
      await p2.locator('#content').fill('Second version');
      await nativePrepare(p2);
      await expect(p2.locator('[data-native-creation-notice]')).toContainText('An earlier New Page submission here is not resolved yet');
      await expect(p2.locator('input[name="_creationOperation"]')).toHaveCount(0);
      expect(await p2.locator('#content').inputValue()).toBe('Second version');
      // Create again: still only a (fenced) preparation; nothing is sent to POST /notes.
      await nativePrepare(p2);
      await expect(p2.locator('input[name="_creationOperation"]')).toHaveCount(0);
      await t.shot(`wp04af1-${host.toLowerCase()}-held-fenced.png`, p2);
      const before = graphOf(t, t.scope(host));
      expect(before.receipts).toEqual([{ operation_id: original.operation_id, state: 'issued', payload_fingerprint: null }]);
      expect(before.notes).toEqual([]);
      expect(t.heldPosts()).toBe(1);
      // The continuation: the Submissions page lists the held original.
      await p2.locator('[data-native-creation-recovery]').click();
      await expect(p2.locator(`input[name="operationId"][value="${original.operation_id}"]`)).toHaveCount(1);
      await t.shot(`wp04af1-${host.toLowerCase()}-held-submissions.png`, p2);

      held.release();
      await navigation;
      await p.waitForURL(/\/notes\/\d+$/);
      const after = graphOf(t, t.scope(host));
      expect(after.notes).toHaveLength(1);
      const [created] = after.notes;
      expect(created).toMatchObject({ title: 'Held A', hex: hex('First version') });
      if (host === 'Chapter') {
        expect(created.chapter_id).toBe(t.chapter.id);
        expect(after.chapterOrder.at(-1).id).toBe(created.id);
      } else {
        expect(created.chapter_id).toBeNull();
        expect(after.placement.at(-1)).toMatchObject({ item_type: 'page', item_id: created.id });
      }
      expect(after.receipts).toHaveLength(1);
      expect(after.receipts[0]).toMatchObject({ operation_id: original.operation_id, state: 'committed' });
      expect(after.links).toEqual([{ note_id: created.id, operation_id: original.operation_id }]);
      expect(t.notes('Retry draft B')).toEqual([]);
      // Resolved: an intentional fresh creation is available again.
      await p2.goto(t.origin + t.newPath(host));
      await nativePrepare(p2);
      await expect(p2.locator('input[name="_creationOperation"]')).toHaveAttribute('data-native-creation-ticket', 'fresh');
      t.evidence(`wp04af1-held-original-${host.toLowerCase()}.json`, { before, after });
    }, { javaScriptEnabled: false, browser });
  });
}

test('WP04A-F1 A4-F1: Close wins over a held original (its answer lost once); the original then creates nothing; a fresh creation follows', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const p = t.page;
    await p.goto(t.origin + t.newPath('Book'));
    await p.locator('#note-create-title').fill('Held A');
    await p.locator('#content').fill('A');
    await nativePrepare(p);
    const [original] = t.ops(t.scope('Book'));
    const held = t.holdNextNativePost();
    const navigation = p.getByRole('button', { name: 'Create', exact: true }).click();
    await held.arrived;
    const p2 = await p.context().newPage();
    await p2.goto(`${t.origin}/creation-operations/recovery?operationType=notes.page.create&scope=${encodeURIComponent(t.scope('Book'))}`);
    // The Close reaches the server; its answer is lost.
    await p2.route((url) => url.pathname === '/creation-operations/recovery/close', async (route) => {
      await route.fetch({ maxRedirects: 0 });
      return route.abort('connectionreset');
    }, { times: 1 });
    await p2.locator(`form:has(input[name="operationId"][value="${original.operation_id}"]) button[type="submit"]`).click().catch(() => {});
    await expect.poll(() => t.op(original.operation_id).state).toBe('closed');
    // The browser shows its own network error page for the lost answer.
    await p2.waitForURL((url) => url.protocol === 'chrome-error:').catch(() => {});
    // The authoritative state is read again, not assumed.
    await p2.goto(`${t.origin}/creation-operations/recovery?operationType=notes.page.create&scope=${encodeURIComponent(t.scope('Book'))}`);
    await expect(p2.locator('[data-creation-recovery-counts]')).toHaveAttribute('data-unused', '0');
    held.release();
    await navigation;
    await expect(p.locator('[data-native-creation-notice]')).toContainText('That submission was cancelled');
    expect(t.notes('Held A')).toEqual([]);
    // The cancelled re-render is a new intentional creation with its own key.
    await expect(p.locator('input[name="_creationOperation"]')).toHaveAttribute('data-native-creation-ticket', 'fresh');
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    await p.waitForURL(/\/notes\/\d+$/);
    const [created] = t.notes('Held A');
    expect(t.identity(created.id)).not.toBe(original.operation_id);
    expect(t.ops(t.scope('Book')).map((op) => op.state).sort()).toEqual(['closed', 'committed']);
  }, { javaScriptEnabled: false, browser });
});

// A4-F2: the reviewer's stale-render replay. A native form is prepared and its
// original submitted; that exact prepared document is then replayed with
// script. Nothing may close, adopt as fresh, or discard the original.
async function staleReplay(t, browser, { title, content, prepareOnly = false, fail = false }) {
  const native = await browser.newContext({ javaScriptEnabled: false });
  const p = await native.newPage();
  await p.goto(t.origin + t.newPath('Book'));
  await p.locator('#note-create-title').fill(title);
  await p.locator('#content').fill(content);
  const prepared = p.waitForResponse((response) => response.url().endsWith('/notes/new/prepare'));
  await nativePrepare(p);
  const html = await (await prepared).text();
  expect(html).toContain('data-native-creation-ticket="fresh"');
  const [row] = t.ops(t.scope('Book'));
  if (!prepareOnly) {
    if (fail) t.db.exec("CREATE TEMP TRIGGER wp04af1_fail BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'rollback'); END");
    await p.getByRole('button', { name: 'Create', exact: true }).click();
    if (fail) {
      await expect(p.locator('input[name="_creationOperation"]')).toHaveAttribute('data-native-creation-ticket', 'retained');
      t.db.exec('DROP TRIGGER temp.wp04af1_fail');
    } else {
      await p.waitForURL(/\/notes\/\d+$/);
    }
  }
  await t.page.context().addCookies(await native.cookies());
  const url = t.origin + t.newPath('Book');
  await t.page.route(url, (route) => route.fulfill({ contentType: 'text/html', body: html }), { times: 1 });
  await t.page.goto(url);
  await expect.poll(() => t.requests.filter((r) => r.method === 'GET' && r.path === '/creation-operations').length).toBeGreaterThan(0);
  await expect(t.createDialog.locator('input[name="_creationOperation"]')).toHaveCount(0);
  return { native, p, row, html };
}

test('WP04A-F1 A4-F2: a stale fresh document of an accepted original closes nothing; only the matching original is recovered', async ({ page, browser }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const { native, row } = await staleReplay(t, browser, { title: 'Accepted A', content: 'Original', fail: true });
    try {
      expect(t.op(row.operation_id).state).toBe('accepted');
      await expect(t.panel()).toBeVisible();
      // The rendered draft survives enhanced initialization, in CodeMirror too.
      await t.single(t.createDialog);
      expect(await t.createDialog.locator('[name="title"]').inputValue()).toBe('Accepted A');
      expect(await t.markdown(t.createDialog)).toBe('Original');
      await t.shot('wp04af1-stale-accepted.png', t.createDialog);
      expect(t.closes()).toHaveLength(0);
      expect(t.op(row.operation_id).state).toBe('accepted');
      expect(t.issues()).toHaveLength(0);
      // Changed values are refused against the bound original; nothing created.
      // The recovered original is verification-only: Create starts nothing new.
      await t.createDialog.locator('[name="title"]').fill('Changed A');
      await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
      expect(t.creates()).toHaveLength(0);
      expect(t.issues()).toHaveLength(0);
      await t.action('Verify re-entered values').click();
      await expect.poll(() => t.creates().length).toBeGreaterThan(0);
      await expect(t.panel()).toBeVisible();
      expect(t.noteCount()).toBe(2);
      expect(t.op(row.operation_id).state).toBe('accepted');
      // The exact original values complete it once, under its own identity.
      await t.createDialog.locator('[name="title"]').fill('Accepted A');
      const creates = t.creates().length;
      await t.action('Verify re-entered values').click();
      await expect.poll(() => t.notes('Accepted A').length).toBe(1);
      expect(t.creates().length).toBeGreaterThan(creates);
      const [created] = t.notes('Accepted A');
      expect(t.identity(created.id)).toBe(row.operation_id);
      expect(t.bytes(created.id).content).toBe('Original');
      expect(t.notes('Changed A')).toEqual([]);
      expect(t.issues()).toHaveLength(0);
      expect(t.closes()).toHaveLength(0);
      for (const r of t.creates()) expect(r.headers['idempotency-key']).toMatch(/^ccr1\./);
      t.evidence('wp04af1-stale-accepted.json', { operation: t.op(row.operation_id), note: created, graph: graphOf(t, t.scope('Book')) });
    } finally {
      await native.close();
    }
  });
});

test('WP04A-F1 A4-F2: a stale fresh document of a committed original closes nothing and loses nothing; the result stays on Submissions', async ({ page, browser }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const { native, row } = await staleReplay(t, browser, { title: 'Committed A', content: 'Done' });
    try {
      expect(t.op(row.operation_id).state).toBe('committed');
      await page.waitForTimeout(500);
      expect(t.closes()).toHaveLength(0);
      expect(t.op(row.operation_id).state).toBe('committed');
      const [created] = t.notes('Committed A');
      expect(t.identity(created.id)).toBe(row.operation_id);
      await page.goto(`${t.origin}/creation-operations/recovery?operationType=notes.page.create&scope=${encodeURIComponent(t.scope('Book'))}`);
      await expect(page.locator(`a[href="/notes/${created.id}"]`).first()).toBeVisible();
      t.evidence('wp04af1-stale-committed.json', { operation: t.op(row.operation_id), graph: graphOf(t, t.scope('Book')) });
    } finally {
      await native.close();
    }
  });
});

test('WP04A-F1 A4-F2: a stale fresh document of an unsent original offers it; Cancel that answers committed shows the result and creates nothing more', async ({ page, browser }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    const { native, p, row } = await staleReplay(t, browser, { title: 'Unsent A', content: 'U', prepareOnly: true });
    try {
      expect(t.op(row.operation_id).state).toBe('issued');
      await expect(t.panel()).toBeVisible();
      expect(t.closes()).toHaveLength(0);
      expect(t.op(row.operation_id).state).toBe('issued');
      // Offered, it fences a new creation.
      await t.createDialog.locator('[name="title"]').fill('Newer draft');
      await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
      expect(t.creates()).toHaveLength(0);
      expect(t.issues()).toHaveLength(0);
      // WP04A-F3: the form's own associated operation is adopted at once
      // (no selection needed) and offers Cancel; the original then arrives
      // elsewhere and commits before that Cancel is pressed.
      await expect(t.panel().locator('[data-creation-action^="select:"]')).toHaveCount(0);
      await expect(t.action(M.cancel)).toBeVisible();
      await p.getByRole('button', { name: 'Create', exact: true }).click();
      await p.waitForURL(/\/notes\/\d+$/);
      const [original] = t.notes('Unsent A');
      await t.action(M.cancel).click();
      await expect.poll(() => t.closes().length).toBeGreaterThan(0);
      // The committed Close answer is presented, never discarded (WP04A-F3:
      // as this form's own created original, its values not compared).
      await expect(t.panel()).toContainText('This form was already submitted, and its Page was created.');
      await expect(t.link('View result')).toHaveAttribute('href', `/notes/${original.id}`);
      await t.shot('wp04af1-stale-cancel-committed.png', t.createDialog);
      expect(t.op(row.operation_id).state).toBe('committed');
      expect(t.identity(original.id)).toBe(row.operation_id);
      expect(t.notes('Newer draft')).toEqual([]);
      expect(t.noteCount()).toBe(3);
      // The newer draft is still in the form.
      expect(await t.createDialog.locator('[name="title"]').inputValue()).toBe('Newer draft');
    } finally {
      await native.close();
    }
  });
});

test('WP04A-F1 A4-F2: script delayed past a native Create — the prepared form is offered, never closed; repeated Create waits for discovery', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    let release;
    const held = new Promise((resolve) => { release = resolve; });
    await page.route(/\/vite\/assets\/main-[^/]+\.js$/, async (route) => { await held; await route.fallback(); }, { times: 1 });
    // A held module script also holds DOMContentLoaded: wait for the markup only.
    await page.goto(t.origin + t.newPath('Book'), { waitUntil: 'commit' });
    await expect(t.createDialog.locator('[data-native-creation-prepare]')).toHaveCount(1);
    await t.createDialog.locator('[name="title"]').fill('Early');
    await t.createDialog.locator('#content').fill('Typed early');
    // No script yet: Create is the native preparation.
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL((url) => url.pathname === '/notes/new/prepare');
    release();
    await expect.poll(() => t.requests.filter((r) => r.method === 'GET' && r.path === '/creation-operations').length).toBeGreaterThan(0);
    await expect(t.createDialog.locator('input[name="_creationOperation"]')).toHaveCount(0);
    await expect(t.panel()).toBeVisible();
    const [row] = t.ops(t.scope('Book'));
    expect(row.state).toBe('issued');
    expect(t.closes()).toHaveLength(0);
    // Resolving it is the user's choice: Cancel original, then Create.
    // WP04A-F3: the prepared form's own operation is adopted directly.
    await t.action(M.cancel).click();
    await expect.poll(() => t.op(row.operation_id).state).toBe('closed');
    // Repeated Create while discovery is held: nothing is issued or sent.
    let releaseList;
    const listHeld = new Promise((resolve) => { releaseList = resolve; });
    await page.route((url) => url.pathname === '/creation-operations', async (route) => {
      if (route.request().method() !== 'GET') return route.fallback();
      await listHeld;
      return route.fallback();
    });
    await page.goto(t.origin + t.newPath('Book'));
    await t.createDialog.locator('[name="title"]').fill('Once');
    const issuesBefore = t.issues().length;
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click({ force: true }).catch(() => {});
    expect(t.issues()).toHaveLength(issuesBefore);
    expect(t.creates()).toHaveLength(0);
    releaseList();
    await page.waitForURL(/\/notes\/\d+$/);
    expect(t.notes('Once')).toHaveLength(1);
    expect(t.notes('Early')).toEqual([]);
    expect(t.closes()).toHaveLength(1);
    t.errors.length = 0;
  });
});

test('WP04A-F1: the fenced native form and its Submissions continuation are keyboard reachable at desktop and narrow widths', async ({ page, browser }) => {
  await withStandalone(page, async (t) => {
    const p = t.page;
    for (const [width, height] of [[1280, 900], [360, 780]]) {
      await p.setViewportSize({ width, height });
      await p.goto(t.origin + t.newPath('Chapter'));
      await nativePrepare(p);
      await p.goto(t.origin + t.newPath('Chapter'));
      await nativePrepare(p);
      const link = p.locator('[data-native-creation-recovery]');
      await expect(link).toBeVisible();
      expect(await p.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
      await link.focus();
      await expect(link).toBeFocused();
      await t.shot(`wp04af1-fenced-${width}.png`, p);
      await p.keyboard.press('Enter');
      await p.waitForURL((url) => url.pathname === '/creation-operations/recovery');
      const cancel = p.locator('[data-creation-recovery-close]').first();
      await cancel.focus();
      await expect(cancel).toBeFocused();
      expect(await p.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
      await t.shot(`wp04af1-submissions-${width}.png`, p);
      await p.keyboard.press('Enter');
      await expect.poll(() => t.ops(t.scope('Chapter')).filter((op) => op.state === 'issued').length).toBe(0);
    }
  }, { javaScriptEnabled: false, browser });
});

// ── H: editor loading and failed transport ──────────────────────────────────
test('H: before CodeMirror loads, and when it cannot load, the standalone form still creates the exact draft once', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withStandalone(page, async (t) => {
    let release;
    const held = new Promise((resolve) => { release = resolve; });
    await page.route(/\/vite\/assets\/notes-editor-codemirror-[^/]+\.js$/, async (route) => { await held; await route.fallback(); }, { times: 1 });
    await page.goto(t.origin + t.newPath('Book'));
    await settled(t, 'Book');
    await expect(t.createDialog.locator('#content')).toBeVisible();
    await t.createDialog.locator('[name="title"]').fill('Before Load');
    await t.createDialog.locator('#content').fill('\n\tTyped early  \n');
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    release();
    const [early] = t.notes('Before Load');
    expect(t.bytes(early.id).content).toBe('\n\tTyped early  \n');

    await page.route(/\/vite\/assets\/notes-editor-codemirror-[^/]+\.js$/, (route) => route.abort('failed'));
    await page.goto(t.origin + t.newPath('Chapter'));
    await settled(t, 'Chapter');
    await expect(t.createDialog.locator('#content')).toBeVisible();
    await expect(t.createDialog.locator('.cm-editor')).toHaveCount(0);
    await t.createDialog.locator('[name="title"]').fill('Without Editor');
    await t.createDialog.locator('#content').fill('Plain\n\n  kept\n');
    await t.shot('h-editor-failed.png', t.createDialog);
    await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL(/\/notes\/\d+$/);
    const [plain] = t.notes('Without Editor');
    expect(t.bytes(plain.id).content).toBe('Plain\n\n  kept\n');
    expect(t.creates()).toHaveLength(2);
    t.errors.length = 0;
  });
});

// ── Responsive ──────────────────────────────────────────────────────────────
for (const [width, height] of [[1280, 900], [390, 800], [320, 640], [1024, 420]]) {
  test(`R: both standalone forms at ${width}×${height} — editing, toolbar, help, Find and Go to line stay usable without sideways scroll`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await withStandalone(page, async (t) => {
      const note = t.noteService.createNote({ bookId: t.book.id, title: 'Responsive Page', content: '# One\n\n| a | b |\n| - | - |\n| 1 | 2 |\n' });
      for (const [label, url, dialog, dialogId] of [
        ['new', t.newPath('Book'), t.createDialog, 'note-create-dialog'],
        ['edit', `/notes/${note.id}/edit`, t.editDialog, 'note-edit-dialog'],
      ]) {
        await page.goto(t.origin + url);
        await expect(dialog).toBeVisible();
        await t.single(dialog);
        const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
        expect(overflow, `${label} ${width}`).toBeLessThanOrEqual(0);
        const toolbar = dialog.getByRole('toolbar', { name: 'Markdown formatting' });
        await expect(toolbar).toBeVisible();
        await dialog.locator('#content-editor .cm-content').click();
        await page.keyboard.press('Control+f');
        await expect(dialog.locator('#content-editor').locator('.cm-search')).toBeVisible();
        await page.keyboard.press('Escape');
        await expect(dialog).toBeVisible();
        await dialog.locator('[name="title"]').focus();
        await expect(dialog.locator('[name="title"]')).toBeFocused();
        await dialog.getByRole('button', { name: label === 'new' ? 'Create' : 'Save', exact: true }).scrollIntoViewIfNeeded();
        await expect(dialog.getByRole('button', { name: label === 'new' ? 'Create' : 'Save', exact: true })).toBeInViewport();
        await t.shot(`r-${label}-${width}x${height}.png`);
        if (label === 'new') await settled(t, 'Book');
      }
      if (width === 320) {
        // A recovery panel is reachable at the narrowest width too.
        await page.goto(t.origin + t.newPath('Book'));
        await t.createDialog.locator('[name="title"]').fill('Narrow');
        await t.loseRequest();
        await t.createDialog.getByRole('button', { name: 'Create', exact: true }).click();
        await t.action(M.checkResult).scrollIntoViewIfNeeded();
        await expect(t.action(M.checkResult)).toBeInViewport();
        expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(0);
        await t.shot('r-recovery-320.png');
      }
    });
  });
}
