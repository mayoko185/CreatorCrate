import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createApp, shelfOf, pagesOf } from '../helpers/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { closeDatabase } from '../../src/db.js';
import { AUTH_CONFIG, TEST_PASSWORD, TEST_USERNAME } from '../helpers/auth.js';
import { graphCreation, installationAuthentication } from '../helpers/native-authentication-double.js';
import { openTestDatabase } from '../helpers/database.js';

// ID-05 — the production Notes creation dialogs on the shared idempotent
// creation controller: Book Detail → New Page, Chapter Detail → New Page and
// Project Detail → Create Note, through the built client, the production CSP,
// the real Notes adapters (ID-04) and disposable SQLite. Original requests are
// lost, withheld or genuinely held inside the server (a gate in front of the
// app, before any route runs) while the browser retries, checks, cancels or
// reloads; SQLite is read directly for every claim.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.CREATION_ID05_SHOTS
  ? path.resolve(process.env.CREATION_ID05_SHOTS)
  : fileURLToPath(new URL('../../test-results/creation-id-05/screens/', import.meta.url));
const EVIDENCE = process.env.CREATION_ID05_EVIDENCE
  ? path.resolve(process.env.CREATION_ID05_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/creation-id-05/sqlite/', import.meta.url));

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

const M = {
  unconfirmed: "We couldn't confirm whether your submission was completed. Your draft is still here.",
  notReceived: 'CreatorCrate has not received the original submission yet.',
  changed: 'You have newer unsaved changes. The original submission needs to be resolved separately.',
  created: 'The original submission was created.',
  createdChanged: 'The original submission was created. Your newer changes are still here and have not been saved.',
  closed: 'The original submission was cancelled and will not run. You can submit your current draft as a new creation.',
  deleted: 'The original submission created a record that has since been deleted. Nothing new was created.',
  mayStillComplete: 'The original submission may still complete. Its submitted values are no longer available in this browser session.',
  unbound: 'CreatorCrate has no record of its values yet, so re-entered values cannot be checked against it.',
  verify: 'CreatorCrate recorded the values it received, so it can check values you re-enter.',
  mismatch: 'The values you re-entered do not match the original submission. Nothing was created or changed, and your draft is still here.',
  transportMissing: 'The latest retry could not be sent from this browser.',
  nativeUnresolved: 'This browser cannot send the submission from here, so nothing was sent this time. The earlier submission may still have completed: check its result before submitting again. Your draft is kept here.',
  inputRefused: 'The submission could not be accepted as sent. Nothing was created; correct it and submit again.',
  candidatesMany: 'Earlier submissions here were not confirmed. Each one is resolved separately: choose one to review it.',
  reviewNotice: 'Your newer changes are shown here but have not been saved.',
  refreshFailed: 'The Page was created, but this page could not refresh.',
};

const esc = (value) => JSON.stringify(value);
const VIEW = (dialogId) => `document.querySelector('#${dialogId} [data-notes-editor-host]').shadowRoot.querySelector('.cm-content').cmTile.root.view`;

async function login(page, origin) {
  await page.goto(`${origin}/login`);
  await page.fill('input[name="username"]', TEST_USERNAME);
  await page.fill('input[name="password"]', TEST_PASSWORD);
  await Promise.all([page.waitForURL((url) => !url.pathname.startsWith('/login')), page.locator('form button[type="submit"]').first().click()]);
}

// A gate ahead of the Notes routes: a matching request is held before its
// route runs (so before admission), and released on demand.
function createGate() {
  const gates = [];
  return {
    gates,
    arm(match) {
      let arrive;
      let release;
      let finish;
      const gate = {
        match, held: false,
        arrived: new Promise((resolve) => { arrive = resolve; }),
        released: new Promise((resolve) => { release = resolve; }),
        finished: new Promise((resolve) => { finish = resolve; }),
      };
      gate.arrive = arrive;
      gate.finish = finish;
      gate.release = () => release();
      gates.push(gate);
      return gate;
    },
    middleware: async (req, res, next) => {
      const gate = gates.find((candidate) => !candidate.held && candidate.match(req));
      if (!gate) return next();
      gate.held = true;
      // 'close' when the browser that sent it has gone (a reload).
      res.on('finish', () => gate.finish(res.statusCode));
      res.on('close', () => gate.finish(res.writableFinished ? res.statusCode : null));
      gate.arrive();
      await gate.released;
      return next();
    },
  };
}

async function withNotes(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id05-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openTestDatabase(path.join(root, 'test.db'));
  let server;
  try {
    const gate = createGate();
    const authentication = installationAuthentication('f'.repeat(64));
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authentication,
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
      // The isolated test seam (after parsing, authentication and CSRF, ahead
      // of the Notes routes): the gate holds a request before admission.
      creationOperationIntegrationRouter: gate.middleware,
    });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const origin = `http://127.0.0.1:${server.address().port}`;
    const { projectService } = app.locals;
    const noteRecords = pagesOf(app);
    const shelf = shelfOf(app);
    const project = projectService.create({ title: 'Alpha Project', status: 'tbd' });
    const other = projectService.create({ title: 'Beta Project', status: 'tbd' });
    db.prepare("INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at) VALUES (?, 'alpha-1.png', 'alpha-1.png', 'png', 'image/png', 1, 1, datetime('now'))").run(project.id);
    const assetId = db.prepare('SELECT id FROM assets ORDER BY id DESC LIMIT 1').get().id;
    const book = shelf.createBook({ title: 'Lore' });
    const chapter = shelf.createChapter({ bookId: book.id, title: 'First Chapter' });
    const otherBook = shelf.createBook({ title: 'Annex' });
    noteRecords.createNote({ chapterId: chapter.id, title: 'Existing Chapter Page' });
    noteRecords.createNote({ bookId: book.id, title: 'Existing Direct Page' });

    const errors = [];
    const consoleErrors = [];
    const requests = [];
    const navigations = [];
    let watching = false;
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') consoleErrors.push(message.text()); });
    page.on('request', (request) => {
      const url = new URL(request.url());
      requests.push({ method: request.method(), path: url.pathname, key: request.headers()['idempotency-key'] || null, body: request.postData() || '', type: request.resourceType() });
    });
    page.on('framenavigated', (frame) => { if (watching && frame === page.mainFrame()) navigations.push(frame.url()); });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    await login(page, origin);

    const hosts = {
      Book: { path: `/notes/books/${book.id}`, dialogId: 'note-create-dialog', close: 'Close New Page', action: '/notes', type: 'notes.page.create', scope: `book:${book.id}`, editor: 'codemirror' },
      Chapter: { path: `/notes/chapters/${chapter.id}`, dialogId: 'note-create-dialog', close: 'Close New Page', action: '/notes', type: 'notes.page.create', scope: `chapter:${chapter.id}`, editor: 'codemirror' },
      Project: { path: `/projects/${project.id}`, dialogId: 'project-note-create-dialog', close: 'Close Create Note', action: `/notes/projects/${project.id}`, type: 'notes.project-note.create', scope: `project:${project.id}`, editor: 'codemirror' },
    };
    let host = null;
    const ctx = () => hosts[host];
    const dialog = () => page.locator(`#${ctx().dialogId}`);
    const panel = () => dialog().locator('[data-creation-recovery]');
    const t = {
      creation: graphCreation(app, { database: db, installation: authentication }).service,
      app, db, origin, page, gate, project, other, assetId, book, chapter, otherBook, noteRecords, requests, navigations, consoleErrors, hosts,
      get host() { return host; },
      get ctx() { return ctx(); },
      dialog, panel,
      title: () => dialog().locator('[name="title"]'),
      create: () => dialog().getByRole('button', { name: 'Create', exact: true }),
      close: () => dialog().getByRole('button', { name: ctx().close }),
      action: (name) => panel().getByRole('button', { name, exact: true }),
      link: (name) => panel().getByRole('link', { name, exact: true }),
      hint: () => page.locator(`[data-creation-hint="${ctx().dialogId}"]`),
      summary: () => dialog().locator('[data-dialog-error]'),
      errorText: () => dialog().locator('[data-dialog-error-text]'),
      feedback: page.locator('[data-dialog-feedback]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      editDialog: page.locator('#note-edit-dialog'),
      trigger: () => (host === 'Project'
        ? page.locator('[data-project-related-notes-region] [data-project-related-note-create]')
        : page.locator(`[data-dialog-open="note-create-dialog"]`).first()),
      visit: async (name, { reload = false } = {}) => {
        watching = false;
        host = name;
        if (reload) await page.reload();
        else await page.goto(origin + ctx().path);
        if (name === 'Project') await expect(page.locator('[data-project-related-note-editor][data-project-related-note-editor-bound="true"]')).toBeAttached();
        navigations.length = 0;
        watching = true;
        await page.evaluate(() => { window.__hostDocument = true; });
      },
      kept: async () => {
        expect(navigations).toEqual([]);
        expect(await page.evaluate(() => window.__hostDocument === true)).toBe(true);
      },
      open: async () => {
        await t.trigger().click();
        await expect(dialog()).toBeVisible();
        // WP04B: every host is written with CodeMirror, the only enhanced
        // Notes editor (the Toast UI branch is gone with that editor).
        expect(ctx().editor).toBe('codemirror');
        await expect(dialog().locator('.cm-content')).toBeVisible();
        await expect(dialog().locator('[class*="toastui"], .ProseMirror')).toHaveCount(0);
      },
      markdown: () => dialog().locator('[data-notes-editor-form]').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      setBody: async (text) => {
        await page.evaluate(({ view, value }) => {
          // eslint-disable-next-line no-new-func
          const cm = new Function(`return ${view}`)();
          cm.focus();
          cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: value }, selection: { anchor: value.length }, userEvent: 'input.paste' });
        }, { view: VIEW(ctx().dialogId), value: text });
      },
      chooseProject: async (id) => {
        const dropdown = dialog().locator('#note-projects-form');
        if (!await dropdown.evaluate((node) => node.open)) await dropdown.locator('summary').click();
        await dropdown.locator(`input[value="${id}"]`).check();
        await dropdown.locator('summary').click();
      },
      chooseAsset: async (id) => {
        const dropdown = dialog().locator('#note-assets-form');
        await expect(dialog().locator('[data-note-assets]')).toBeVisible();
        if (!await dropdown.evaluate((node) => node.open)) await dropdown.locator('summary').click();
        await dropdown.locator(`input[value="${id}"]`).check();
        await dropdown.locator('summary').click();
      },
      chooseLocation: async (label) => {
        await dialog().locator('#note-location-dropdown summary').click();
        await dialog().locator('#note-location-dropdown label', { hasText: label }).click();
        await expect(dialog().locator('#note-location-dropdown summary')).toContainText(label);
      },
      // A whole draft for the current host.
      fill: async ({ title, body, project: withProject = false, asset = false, location = 'chapter' }) => {
        await t.title().fill(title);
        await t.setBody(body);
        if (host === 'Project') {
          if (location) await t.chooseLocation(location === 'chapter' ? 'Chapter: Lore / First Chapter' : 'Book: Lore (direct Pages)');
          if (asset) await t.chooseAsset(assetId);
        } else {
          if (withProject) await t.chooseProject(project.id);
          if (asset) await t.chooseAsset(assetId);
        }
      },
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === ctx().action),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      statuses: () => requests.filter((r) => r.method === 'GET' && r.path === '/creation-operations/status'),
      closes: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations/close'),
      notes: (title) => db.prepare('SELECT * FROM notes WHERE title = ? ORDER BY id').all(title),
      noteCount: () => db.prepare('SELECT COUNT(*) AS n FROM notes').get().n,
      receipts: () => db.prepare("SELECT operation_id, operation_type, target_scope, state, payload_fingerprint, result_refs, outcome_code FROM creation_operations ORDER BY issued_at, operation_id").all(),
      receipt: (id) => db.prepare('SELECT operation_id, operation_type, target_scope, state, payload_fingerprint, result_refs, outcome_code FROM creation_operations WHERE operation_id = ?').get(id),
      identity: (noteId) => db.prepare('SELECT note_id, operation_id FROM note_creation_operations WHERE note_id = ?').get(noteId) ?? null,
      bookContents: (bookId = book.id) => db.prepare('SELECT item_type, item_id, sort_order FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(bookId),
      chapterPages: () => db.prepare('SELECT id, title, sort_order FROM notes WHERE chapter_id = ? ORDER BY sort_order, id').all(chapter.id),
      projectLinks: (noteId) => db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(noteId).map((row) => row.project_id),
      assetLinks: (noteId) => db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id').all(noteId).map((row) => row.asset_id),
      revisions: (noteId) => db.prepare('SELECT COUNT(*) AS n FROM note_revisions WHERE note_id = ?').get(noteId).n,
      activity: (noteId) => db.prepare("SELECT COUNT(*) AS n FROM application_logs WHERE event = 'note.created' AND context_json LIKE ?").get(`%"noteId":${noteId}%`).n
        + db.prepare("SELECT COUNT(*) AS n FROM application_logs WHERE event = 'note.created' AND context_json LIKE ?").get(`%"id":${noteId},%`).n,
      evidence: (name, value) => {
        fs.mkdirSync(EVIDENCE, { recursive: true });
        fs.writeFileSync(path.join(EVIDENCE, name), `${JSON.stringify(value, null, 2)}\n`);
      },
      shot: async (name, target = page) => {
        fs.mkdirSync(SHOTS, { recursive: true });
        await target.screenshot({ path: path.join(SHOTS, name) });
      },
      dropFetch: () => page.evaluate(() => { window.__fetch = window.fetch; window.fetch = undefined; }),
      restoreFetch: () => page.evaluate(() => { window.fetch = window.__fetch; }),
      // The next keyed creation POST reaches the server and commits, but its
      // answer never reaches the page.
      loseResponse: () => page.route((url) => url.pathname === ctx().action, async (route) => {
        if (route.request().method() !== 'POST') return route.fallback();
        await route.fetch();
        return route.abort('connectionreset');
      }, { times: 1 }),
      // The next keyed creation POST never reaches the server.
      loseRequest: () => page.route((url) => url.pathname === ctx().action, (route) => (route.request().method() === 'POST'
        ? route.abort('connectionreset')
        : route.fallback()), { times: 1 }),
      operationId: () => page.evaluate((key) => {
        const registry = window.__creatorCrateCreationOperations;
        return registry?.sessions.get(key)?.current?.operationId ?? null;
      }, `notes:${ctx().scope}`),
      stored: () => page.evaluate(() => JSON.parse(localStorage.getItem('creatorcrate.creation-operations') || 'null')),
      violations: () => page.evaluate(() => window.__policyViolations),
    };
    await run(t);
    expect(errors).toEqual([]);
    expect(await page.evaluate(() => window.__policyViolations).catch(() => [])).toEqual([]);
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const HOSTS = ['Book', 'Chapter', 'Project'];

// ── A, B, C: normal keyed creation, exact source, placement, Connections ──
for (const name of HOSTS) {
  test(`A/B/C: ${name} creates once under one key with exact source, placement and Connections`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await withNotes(page, async (t) => {
      const response = await page.request.get(t.origin + t.hosts[name].path);
      expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
      await t.visit(name);
      await t.open();
      const form = t.dialog().locator('[data-notes-editor-form]');
      expect(await form.getAttribute('data-creation-operation')).toBe(t.ctx.type);
      expect(await form.getAttribute('data-creation-scope')).toBe(t.ctx.scope);
      // WP04A-3: Project Create Note is CodeMirror too, so every host is held
      // to the same exact source (Toast UI could not keep it).
      const body = `\n\t${name} source  \n\n\`\`\`sh\n    echo "ok"\n\`\`\`\n<b>kept</b> — ✓ 日本語\n\n`;
      await t.fill({ title: `${name} Created`, body, project: true, asset: true, location: 'chapter' });
      const sent = await t.markdown();
      expect(esc(sent)).toBe(esc(body));
      await t.create().click();
      await expect(t.dialog()).toBeHidden();
      const message = name === 'Project' ? `Note “${name} Created” created.` : `Page “${name} Created” created.`;
      await expect(t.feedback).toContainText(message);
      await t.kept();
      expect(t.issues()).toHaveLength(1);
      expect(t.creates()).toHaveLength(1);
      const [post] = t.creates();
      expect(post.key).toMatch(/^cco1\./);
      const fields = new URLSearchParams(post.body);
      expect(esc(fields.get('content'))).toBe(esc(sent));
      expect(fields.has('_creationOperation')).toBe(false);
      const [note] = t.notes(`${name} Created`);
      expect(esc(note.content)).toBe(esc(sent));
      if (name === 'Book') {
        expect(note.chapter_id).toBeNull();
        expect(t.bookContents().at(-1)).toMatchObject({ item_type: 'page', item_id: note.id });
      } else {
        expect(note.chapter_id).toBe(t.chapter.id);
        expect(t.chapterPages().at(-1)).toMatchObject({ id: note.id });
      }
      expect(t.projectLinks(note.id)).toEqual([t.project.id]);
      expect(t.assetLinks(note.id)).toEqual([t.assetId]);
      const [receipt] = t.receipts();
      expect(receipt).toMatchObject({ operation_type: t.ctx.type, target_scope: t.ctx.scope, state: 'committed' });
      expect(receipt.payload_fingerprint).toEqual(expect.any(String));
      expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'note', id: note.id, key: receipt.operation_id }]);
      expect(t.identity(note.id)).toEqual({ note_id: note.id, operation_id: receipt.operation_id });
      expect(t.revisions(note.id)).toBe(0);
      await expect(page.locator('[data-page-view]').first()).toHaveAttribute('href', `/notes/${note.id}`);
      expect(await t.stored()).toBeNull();
      // The next Create is a new intentional creation: blank, no panel.
      await t.open();
      await expect(t.title()).toHaveValue('');
      expect(await t.markdown()).toBe('');
      await expect(t.panel()).toBeHidden();
      if (name === 'Book') {
        // An explicit empty body is sent as '' under its own new key.
        await t.title().fill('Empty Book Page');
        await t.create().click();
        await expect(t.dialog()).toBeHidden();
        const empty = t.creates().at(-1);
        expect(new URLSearchParams(empty.body).get('content')).toBe('');
        expect(empty.key).not.toBe(post.key);
        expect(t.notes('Empty Book Page')[0].content).toBe('');
      } else {
        await t.close().click();
        await expect(t.dialog()).toBeHidden();
      }
      t.evidence(`a-${name.toLowerCase()}-normal.json`, {
        note, receipts: t.receipts(), identity: t.identity(note.id), bookContents: t.bookContents(), chapterPages: t.chapterPages(),
        projects: t.projectLinks(note.id), assets: t.assetLinks(note.id), revisions: t.revisions(note.id),
      });
      expect(t.consoleErrors).toEqual([]);
    });
  });
}

// ── D, F, G, M, Y (+ the WP04A-2 regression): a committed create whose
// answer is lost is recovered under its original identity, never twice ──
for (const name of HOSTS) {
  test(`D/F/G/M: ${name} lost answer after commit — no second Page; exact retry or Check result recovers the original`, async ({ page }) => {
    await withNotes(page, async (t) => {
      await t.visit(name);
      await t.open();
      const body = `${name} lost answer\n\tkept  \n`;
      const title = `${name} Uncertain`;
      await t.fill({ title, body, project: true, location: 'chapter' });
      await t.loseResponse();
      await t.create().click();
      await expect(t.panel()).toContainText(M.unconfirmed);
      await expect(t.dialog()).toBeVisible();
      // Committed once, with its receipt; the dialog keeps the draft.
      expect(t.notes(title)).toHaveLength(1);
      const [original] = t.notes(title);
      const receipt = t.receipts().at(-1);
      expect(receipt.state).toBe('committed');
      expect(t.identity(original.id)?.operation_id).toBe(receipt.operation_id);
      await expect(t.title()).toHaveValue(title);
      await expect(t.action('Check result')).toBeVisible();
      await expect(t.action('Retry original submission')).toBeVisible();
      await expect(t.action('Cancel original submission')).toBeVisible();
      await expect(t.action('Discard draft')).toBeVisible();
      const operationId = await t.operationId();
      expect(operationId).toBe(receipt.operation_id);
      expect((await t.stored())?.ops?.map((op) => op.id)).toEqual([operationId]);
      await t.shot(`d-${name.toLowerCase()}-uncertain.png`, t.dialog());

      // M: transport gone while unresolved — nothing native, the warning stays.
      await t.dropFetch();
      await t.create().click();
      await expect(t.errorText()).toHaveText(M.nativeUnresolved);
      await expect(t.panel()).toContainText(M.unconfirmed);
      await t.action('Retry original submission').click();
      await expect(t.panel()).toContainText(M.transportMissing);
      await expect(t.panel()).toContainText(M.unconfirmed);
      await page.waitForTimeout(200);
      expect(t.creates()).toHaveLength(1);
      await t.kept();
      await t.restoreFetch();
      await t.shot(`m-${name.toLowerCase()}-transport-missing.png`, t.dialog());

      // Recovery: Chapter retries the original exactly, Book checks its
      // result (read-only), Project presses Create again with the unchanged
      // draft (which resends the original, never a new key).
      if (name === 'Book') {
        await t.action('Check result').click();
      } else if (name === 'Chapter') {
        await t.action('Retry original submission').click();
      } else {
        await t.create().click();
      }
      await expect(t.dialog()).toBeHidden();
      const message = name === 'Project' ? `Note “${title}”` : `Page “${title}”`;
      await expect(t.feedback).toContainText(message);
      await expect(page.locator('[data-page-view]').first()).toHaveAttribute('href', `/notes/${original.id}`);
      expect(t.notes(title)).toHaveLength(1);
      expect(t.issues()).toHaveLength(1);
      const keys = new Set(t.creates().map((request) => request.key));
      expect(keys.size).toBe(1);
      if (name === 'Book') {
        expect(t.creates()).toHaveLength(1);
        expect(t.statuses()).toHaveLength(1);
      } else {
        expect(t.creates()).toHaveLength(2);
        expect(new URLSearchParams(t.creates()[1].body).get('content')).toBe(new URLSearchParams(t.creates()[0].body).get('content'));
      }
      // Replay wrote nothing: one placement, the same Connections, no revision.
      if (name === 'Book') expect(t.bookContents().filter((row) => row.item_type === 'page' && row.item_id === original.id)).toHaveLength(1);
      else expect(t.chapterPages().filter((row) => row.id === original.id)).toHaveLength(1);
      expect(t.projectLinks(original.id)).toEqual([t.project.id]);
      expect(t.revisions(original.id)).toBe(0);
      expect(t.receipt(operationId).state).toBe('committed');
      expect(await t.stored()).toBeNull();
      await t.kept();
      t.evidence(`d-${name.toLowerCase()}-lost-answer.json`, {
        notes: t.notes(title), receipt: t.receipt(operationId), identity: t.identity(original.id),
        creates: t.creates().map((r) => ({ key: r.key.slice(0, 12), content: new URLSearchParams(r.body).get('content') })),
        issues: t.issues().length, statuses: t.statuses().length,
      });
      // A new intentional creation afterwards shows no recovery.
      await t.open();
      await expect(t.panel()).toBeHidden();
      await t.close().click();
    });
  });
}

// The WP04A-2 characterization (notes-new-page-codemirror D4: a second Create
// after a lost answer made a second Page) as a no-duplicate regression on the
// real integrated Chapter dialog.
test('WP04A-2 regression: Chapter New Page — a second Create after a lost answer returns the original Page; count stays one', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Retried', body: 'retried body\n', project: true });
    await t.chooseAsset(t.assetId);
    await t.loseResponse();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const counts = { afterLoss: t.notes('Retried').length };
    const [original] = t.notes('Retried');
    await expect(t.create()).toBeEnabled();
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    counts.afterRetry = t.notes('Retried').length;
    counts.posts = t.creates().length;
    counts.issues = t.issues().length;
    counts.keys = new Set(t.creates().map((request) => request.key)).size;
    expect(counts).toEqual({ afterLoss: 1, afterRetry: 1, posts: 2, issues: 1, keys: 1 });
    await expect(page.locator('[data-page-view]').first()).toHaveAttribute('href', `/notes/${original.id}`);
    expect(t.chapterPages().filter((row) => row.title === 'Retried')).toHaveLength(1);
    expect(t.projectLinks(original.id)).toEqual([t.project.id]);
    expect(t.assetLinks(original.id)).toEqual([t.assetId]);
    const receipt = t.receipts().at(-1);
    expect(receipt.state).toBe('committed');
    expect(t.identity(original.id)?.operation_id).toBe(receipt.operation_id);
    const listed = page.locator('.notes-chapter-pages .notes-page-nav-link', { hasText: 'Retried' });
    await expect(listed).toHaveCount(1);
    t.evidence('wp04a2-regression.json', { counts, note: original, receipt, chapterPages: t.chapterPages() });
  });
});

// ── E: a request lost before admission is retried exactly; nothing is bound ──
test('E: a Book New Page request lost before admission stays the same operation; Check says not received; the exact retry creates once', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.fill({ title: 'Never arrived', body: 'first try\n' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    expect(t.notes('Never arrived')).toHaveLength(0);
    const operationId = await t.operationId();
    expect(t.receipt(operationId)).toMatchObject({ state: 'issued', payload_fingerprint: null });
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.notReceived);
    expect(t.creates()).toHaveLength(1);
    await t.action('Retry original submission').click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Never arrived')).toHaveLength(1);
    expect(new Set(t.creates().map((request) => request.key)).size).toBe(1);
    expect(t.issues()).toHaveLength(1);
    expect(t.receipt(operationId).state).toBe('committed');
  });
});

// Start a draft, lose the committed answer, then edit the draft to B.
async function lostThenChanged(t, page, { title, body, changedTitle, changedBody, location = 'chapter' }) {
  await t.open();
  await t.fill({ title, body, project: true, location });
  await t.loseResponse();
  await t.create().click();
  await expect(t.panel()).toContainText(M.unconfirmed);
  const [original] = t.notes(title);
  expect(original).toBeTruthy();
  await t.title().fill(changedTitle);
  await t.setBody(changedBody);
  await expect(t.panel()).toContainText(M.changed);
  // Create with a changed draft is refused while the original is unresolved.
  const posts = t.creates().length;
  await t.create().click();
  await page.waitForTimeout(150);
  expect(t.creates()).toHaveLength(posts);
  expect(t.issues()).toHaveLength(1);
  return original;
}

// ── H, I: changed draft while uncertain; Review changes hands B to the
// created Page's own Edit Page dialog over its current saved values ──
for (const name of ['Chapter', 'Project']) {
  test(`H/I: ${name} — the recovered original exists once; newer changes stay unsaved until reviewed and explicitly saved to that Page`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await withNotes(page, async (t) => {
      await t.visit(name);
      const original = await lostThenChanged(t, page, {
        title: `${name} A`, body: 'Body A\n\tline  \n',
        changedTitle: `${name} B`, changedBody: 'Body B\n\tnewer  \n',
      });
      // The Page was independently given a second Project meanwhile.
      t.db.prepare('INSERT INTO note_projects (note_id, project_id) VALUES (?, ?)').run(original.id, t.other.id);
      if (name === 'Project') await t.chooseLocation('Book: Lore (direct Pages)');
      await t.action('Check result').click();
      await expect(t.panel()).toContainText(M.createdChanged);
      await expect(t.link('View result')).toHaveAttribute('href', `/notes/${original.id}`);
      for (const label of ['Review changes', 'Discard newer changes', 'Create another']) await expect(t.action(label)).toBeVisible();
      expect(t.notes(`${name} A`)).toHaveLength(1);
      expect(t.notes(`${name} B`)).toHaveLength(0);
      expect(t.noteCount()).toBe(3);
      await t.shot(`h-${name.toLowerCase()}-created-changed.png`, t.dialog());
      // Closing keeps it all (no Discard question); the page says so.
      await t.close().click();
      await expect(t.dialog()).toBeHidden();
      await expect(t.confirmation).toBeHidden();
      await expect(t.hint()).toContainText(M.createdChanged);
      await t.hint().getByRole('button', { name: 'Review submission' }).click();
      await expect(t.dialog()).toBeVisible();
      await expect(t.title()).toHaveValue(`${name} B`);

      const statuses = t.statuses().length;
      await t.action('Review changes').click();
      const edit = t.editDialog;
      await expect(edit).toBeVisible();
      await expect(t.dialog()).toBeHidden();
      await expect(t.feedback).toContainText(name === 'Project' ? `Note “${name} A”` : `Page “${name} A”`);
      await expect(edit.locator('[data-note-creation-review-notice]')).toContainText(M.reviewNotice);
      await expect(edit.locator('[name="title"]')).toHaveValue(`${name} B`);
      await expect(edit.locator('.cm-content')).toBeVisible();
      const editForm = edit.locator('[data-notes-editor-form]');
      const draftBody = 'Body B\n\tnewer  \n';
      expect(esc(await editForm.evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()))).toBe(esc(draftBody));
      // The independent change is kept, the authoritative baseline shown.
      await expect(edit.locator(`#note-projects-form input[value="${t.other.id}"]`)).toBeChecked();
      await expect(edit.locator(`#note-projects-form input[value="${t.project.id}"]`)).toBeChecked();
      if (name === 'Project') {
        await expect(edit.locator('[data-note-creation-review-placement]')).toContainText('Saving does not move the Page');
        await expect(edit.locator('#note-move-target')).toHaveValue(`book:${t.book.id}`);
      }
      // Nothing written yet.
      const unsaved = t.notes(`${name} A`)[0];
      expect(unsaved.content).toBe(original.content);
      expect(t.revisions(original.id)).toBe(0);
      expect(t.statuses()).toHaveLength(statuses);
      await t.shot(`i-${name.toLowerCase()}-review-edit.png`, edit);

      await edit.getByRole('button', { name: 'Save', exact: true }).click();
      await expect(edit).toBeHidden();
      const [saved] = t.notes(`${name} B`);
      expect(saved.id).toBe(original.id);
      expect(esc(saved.content)).toBe(esc(draftBody));
      expect(t.projectLinks(original.id)).toEqual([t.project.id, t.other.id].sort((a, b) => a - b));
      // An ordinary existing-Page update: it keeps the earlier version.
      expect(t.revisions(original.id)).toBe(1);
      // No move was made: placement unchanged.
      expect(saved.chapter_id).toBe(t.chapter.id);
      expect(t.notes(`${name} A`)).toHaveLength(0);
      expect(t.noteCount()).toBe(3);
      expect(t.issues()).toHaveLength(1);
      expect(t.creates()).toHaveLength(1);
      expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${original.id}`)).toHaveLength(1);
      expect(t.identity(original.id)?.operation_id).toBe(t.receipts().at(-1).operation_id);
      if (name === 'Chapter') {
        await expect(page.locator('.notes-chapter-pages .notes-page-nav-link', { hasText: `${name} B` })).toHaveCount(1);
        await expect(page.locator('[data-note-creation-review] dialog')).toHaveCount(0);
      }
      // The creation dialog is a fresh one again.
      await t.open();
      await expect(t.title()).toHaveValue('');
      await expect(t.panel()).toBeHidden();
      await t.close().click();
      t.evidence(`i-${name.toLowerCase()}-review.json`, {
        note: saved, revisions: t.revisions(original.id), projects: t.projectLinks(original.id), receipts: t.receipts(),
      });
      await t.kept();
    });
  });
}

// ── J, K: Discard newer changes; Create another intentionally ──
test('J/K: Book — Discard newer changes completes the original only; Create another makes a second Page under a new key', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    const original = await lostThenChanged(t, page, { title: 'Kept A', body: 'A\n', changedTitle: 'Newer B', changedBody: 'B\n' });
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.createdChanged);
    await t.action('Discard newer changes').click();
    await expect(t.dialog()).toBeHidden();
    await expect(t.feedback).toContainText('Page “Kept A”');
    expect(t.notes('Kept A')).toHaveLength(1);
    expect(t.notes('Newer B')).toHaveLength(0);
    expect(t.notes('Kept A')[0].content).toBe(original.content);
    await t.open();
    await expect(t.title()).toHaveValue('');
    await expect(t.panel()).toBeHidden();

    // K: same again, then Create another.
    await t.fill({ title: 'Second A', body: 'A2\n' });
    await t.loseResponse();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    await t.title().fill('Second B');
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.createdChanged);
    const keys = new Set(t.creates().map((request) => request.key));
    await t.action('Create another').click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Second A')).toHaveLength(1);
    expect(t.notes('Second B')).toHaveLength(1);
    const anotherKey = t.creates().at(-1).key;
    expect(keys.has(anotherKey)).toBe(false);
    expect(t.issues()).toHaveLength(3);
  });
});

// ── L: definitive refusals; the corrected draft is a new operation ──
test('L: Book empty title is a durable refusal with its field message; Project without a location is refused before admission and fenced by Close', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.setBody('Kept\tbody  \n');
    await t.create().click();
    await expect(t.dialog().locator('#note-create-title-error')).toHaveText('Title is required.');
    await expect(t.title()).toBeFocused();
    const refused = t.receipts().at(-1);
    expect(refused).toMatchObject({ state: 'rejected', outcome_code: 'NOTE_INVALID' });
    expect(esc(await t.markdown())).toBe(esc('Kept\tbody  \n'));
    await t.title().fill('Corrected');
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Corrected')).toHaveLength(1);
    expect(t.notes('Corrected')[0].content).toBe('Kept\tbody  \n');
    expect(t.creates().at(-1).key).not.toBe(t.creates()[0].key);
    expect(t.issues()).toHaveLength(2);

    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'No location', body: 'Body', location: null });
    await t.create().click();
    await expect(t.dialog().locator('#targetContainer-error, [data-dialog-field="targetContainer"] .field-error-message')).toContainText('Choose a Book or Chapter');
    await expect(t.panel()).toContainText(M.inputRefused);
    const fenced = t.receipts().at(-1);
    expect(fenced).toMatchObject({ operation_type: 'notes.project-note.create', state: 'closed', payload_fingerprint: null });
    expect(t.closes()).toHaveLength(1);
    await t.chooseLocation('Chapter: Lore / First Chapter');
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('No location')).toHaveLength(1);
    expect(t.receipts().at(-1).state).toBe('committed');
    t.evidence('l-refusals.json', { receipts: t.receipts() });
  });
});

// ── V: confirmed creation whose host refresh fails; only the read retries ──
test('V: Book — a created Page whose host refresh fails stays created; Retry refresh only reads', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.fill({ title: 'Refresh fails', body: 'x\n' });
    await page.route((url) => url.pathname === t.ctx.path, (route) => (route.request().resourceType() === 'fetch'
      ? route.fulfill({ status: 503, body: 'down' })
      : route.fallback()), { times: 1 });
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    await expect(t.feedback).toContainText(M.refreshFailed);
    await expect(t.feedback).toContainText('Page “Refresh fails” created.');
    const retry = page.locator('[data-chapter-refresh-retry]');
    await expect(retry).toBeVisible();
    expect(t.notes('Refresh fails')).toHaveLength(1);
    const posts = t.creates().length;
    await retry.click();
    await expect(t.feedback).not.toContainText(M.refreshFailed);
    await expect(page.locator('.notes-book-detail-sidebar:not(.notes-book-detail-sidebar--embedded) a', { hasText: 'Refresh fails' })).toHaveCount(1);
    expect(t.creates()).toHaveLength(posts);
    expect(t.notes('Refresh fails')).toHaveLength(1);
    // Settled: the next Create is ordinary.
    await t.open();
    await expect(t.panel()).toBeHidden();
    await t.fill({ title: 'After refresh', body: 'y\n' });
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('After refresh')).toHaveLength(1);
  });
});

// ── W: the original's result was deleted ──
test('W: Chapter — an original created and since deleted is reported deleted; nothing new is created', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Gone soon', body: 'g\n' });
    await t.loseResponse();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const [original] = t.notes('Gone soon');
    t.noteRecords.deleteNote(original.id);
    expect(t.identity(original.id)).toBeNull();
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.deleted);
    await expect(t.action('Create another')).toBeVisible();
    expect(t.noteCount()).toBe(2);
    await t.action('Retry original submission').count().then((n) => expect(n).toBe(0));
    await t.create().click();
    await page.waitForTimeout(150);
    expect(t.noteCount()).toBe(2);
    expect(t.creates()).toHaveLength(1);
    await t.action('Discard draft').click();
    await expect(t.title()).toHaveValue('');
  });
});

// The browser's own keyed creation POST is forwarded to the server, where the
// gate holds it before any route runs, while the page is told the connection
// was reset: the original is genuinely still travelling.
async function holdOriginal(t, page, title) {
  const gate = t.gate.arm((req) => req.method === 'POST' && req.path === t.ctx.action && Boolean(req.get('idempotency-key')));
  let forwarded;
  await page.route((url) => url.pathname === t.ctx.action, async (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    forwarded = route.fetch().then((response) => response.status(), () => null);
    await gate.arrived;
    return route.abort('connectionreset');
  }, { times: 1 });
  await t.create().click();
  await expect(t.panel()).toContainText(M.unconfirmed);
  expect(t.notes(title)).toHaveLength(0);
  return { gate, forwarded: () => forwarded };
}

// ── N, O, P: atomic Close against the held original ──
test('N: Chapter — Close wins before the held original arrives; the late original is refused; the draft is created under a new key', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Raced', body: 'raced body\n' });
    const held = await holdOriginal(t, page, 'Raced');
    const operationId = await t.operationId();
    expect(t.receipt(operationId)).toMatchObject({ state: 'issued' });
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    expect(t.receipt(operationId).state).toBe('closed');
    held.gate.release();
    expect(await held.gate.finished).toBe(409);
    expect(await held.forwarded()).toBe(409);
    expect(t.notes('Raced')).toHaveLength(0);
    expect(t.receipt(operationId).state).toBe('closed');
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Raced')).toHaveLength(1);
    expect(t.issues()).toHaveLength(2);
    expect(t.creates().at(-1).key).not.toBe(t.creates()[0].key);
    t.evidence('n-close-wins.json', { closed: t.receipt(operationId), receipts: t.receipts(), notes: t.notes('Raced') });
  });
});

test('O: Project — the held original commits before Close; Close recovers the created Note and keeps newer changes unsaved', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Won first', body: 'won body', location: 'chapter' });
    const held = await holdOriginal(t, page, 'Won first');
    held.gate.release();
    expect(await held.gate.finished).toBe(201);
    expect(t.notes('Won first')).toHaveLength(1);
    await t.title().fill('Won first, edited');
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.createdChanged);
    expect(t.receipts().at(-1).state).toBe('committed');
    expect(t.noteCount()).toBe(3);
    await expect(t.title()).toHaveValue('Won first, edited');
    await t.action('Discard newer changes').click();
    await expect(t.dialog()).toBeHidden();
    await expect(page.locator('[data-project-related-note]', { hasText: 'Won first' })).toHaveCount(1);
  });
});

test('P: Book — a lost Close answer keeps the original unresolved; Check result then shows it was cancelled', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.fill({ title: 'Close lost', body: 'c\n' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const operationId = await t.operationId();
    await page.route('**/creation-operations/close', async (route) => { await route.fetch(); await route.abort('connectionreset'); }, { times: 1 });
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText('The latest request could not reach CreatorCrate.');
    await expect(t.panel()).toContainText(M.unconfirmed);
    expect(t.receipt(operationId).state).toBe('closed');
    // Still the original's: a changed-draft Create is refused, nothing new issued.
    await t.title().fill('Close lost, changed');
    await t.create().click();
    await page.waitForTimeout(150);
    expect(t.issues()).toHaveLength(1);
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.closed);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Close lost, changed')).toHaveLength(1);
    expect(t.notes('Close lost')).toHaveLength(0);
  });
});

// ── Q: close/reopen, local discard, host replacement, stale answers ──
test('Q1: Chapter — an unresolved creation closes without a question, reopens with the same editor; Discard draft keeps the original operation', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Kept open', body: 'kept body\n' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    await t.dialog().locator('[data-notes-editor-form]').evaluate((form) => { form.__creatorCrateNotesEditor.__mark = true; });
    await t.close().click();
    await expect(t.dialog()).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    await expect(t.hint()).toContainText(M.unconfirmed);
    await t.shot('q-chapter-hint.png', page.locator('main'));
    await t.open();
    await expect(t.title()).toHaveValue('Kept open');
    expect(await t.dialog().locator('[data-notes-editor-form]').evaluate((form) => form.__creatorCrateNotesEditor.__mark === true)).toBe(true);
    expect(await page.locator('.cm-editor').count()).toBe(1);
    await t.action('Discard draft').click();
    await expect(t.title()).toHaveValue('');
    expect(await t.markdown()).toBe('');
    await expect(t.panel()).toContainText('Your draft was discarded. The original submission still needs to be resolved.');
    await t.action('Retry original submission').click();
    await expect(t.dialog()).toBeHidden();
    const [note] = t.notes('Kept open');
    expect(note.content).toBe('kept body\n');
    expect(t.noteCount()).toBe(3);
    expect(new Set(t.creates().map((request) => request.key)).size).toBe(1);
  });
});

test('Q2: Project — a held status answer arrives after the dialog was replaced; the new host shows it, and the original is retried exactly once', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Replaced host', body: 'replaced body', location: 'book' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    // Reopen keeps the same mounted dialog.
    await t.close().click();
    await expect(t.dialog()).toBeHidden();
    await t.dialog().evaluate((node) => { node.__mark = true; });
    await t.trigger().click();
    await expect(t.dialog()).toBeVisible();
    expect(await t.dialog().evaluate((node) => node.__mark === true)).toBe(true);
    await expect(t.title()).toHaveValue('Replaced host');
    // A held status read, then the dialog is replaced while it waits.
    let releaseStatus;
    const statusHeld = new Promise((resolve) => { releaseStatus = resolve; });
    await page.route('**/creation-operations/status', async (route) => { await statusHeld; await route.fallback(); }, { times: 1 });
    await t.action('Check result').click();
    await t.close().click();
    await expect(t.dialog()).toBeHidden();
    await t.dialog().evaluate((node) => node.remove());
    await t.trigger().click();
    await expect(t.dialog()).toBeVisible();
    expect(await t.dialog().evaluate((node) => node.__mark === true)).toBe(false);
    await expect(t.title()).toHaveValue('');
    releaseStatus();
    await expect(t.panel()).toContainText(M.notReceived);
    // The replacement form holds only its defaults: no newer changes claimed.
    await expect(t.panel()).not.toContainText(M.changed);
    expect(t.creates()).toHaveLength(1);
    await t.action('Retry original submission').click();
    await expect(t.dialog()).toBeHidden();
    const [note] = t.notes('Replaced host');
    expect(note.content).toBe('replaced body');
    expect(note.chapter_id).toBeNull();
    expect(t.creates()).toHaveLength(2);
    expect(new Set(t.creates().map((request) => request.key)).size).toBe(1);
    await expect(page.locator('[data-project-related-note]', { hasText: 'Replaced host' })).toHaveCount(1);
  });
});

// ── R, U: reload with browser metadata ──
test('R/U: Book — after a reload an unbound held original offers only Check and Cancel; when it commits, newer edits stay unsaved', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.fill({ title: 'Reloaded', body: 'reloaded body\n' });
    const gate = t.gate.arm((req) => req.method === 'POST' && req.path === '/notes' && Boolean(req.get('idempotency-key')));
    await t.create().click();
    await gate.arrived;
    const [stored] = (await t.stored()).ops;
    // Recorded before the request left (still 'issued' until any answer).
    expect(stored).toMatchObject({ t: 'notes.page.create', s: t.ctx.scope, st: 'issued' });
    expect(Object.keys(stored).sort()).toEqual(['d', 'id', 'k', 's', 'st', 't']);
    await t.visit('Book', { reload: true });
    await expect(t.hint()).toContainText(M.unconfirmed);
    await t.hint().getByRole('button', { name: 'Review submission' }).click();
    await expect(t.panel()).toContainText(M.mayStillComplete);
    await expect(t.panel()).toContainText(M.unbound);
    await expect(t.action('Check result')).toBeVisible();
    await expect(t.action('Cancel original submission')).toBeVisible();
    await expect(t.action('Retry original submission')).toHaveCount(0);
    await expect(t.action('Verify re-entered values')).toHaveCount(0);
    await t.shot('u-book-unbound-after-reload.png', t.dialog());
    await t.title().fill('Typed after reload');
    const posts = t.creates().length;
    await t.create().click();
    await page.waitForTimeout(150);
    expect(t.creates()).toHaveLength(posts);
    // The original, still held in the server since before the reload, runs now.
    gate.release();
    await expect.poll(() => t.notes('Reloaded').length).toBe(1);
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.createdChanged);
    expect(t.notes('Reloaded')).toHaveLength(1);
    expect(t.notes('Typed after reload')).toHaveLength(0);
    await expect(t.link('View result')).toHaveAttribute('href', `/notes/${t.notes('Reloaded')[0].id}`);
    // The native recovery page names the Notes operation and its result.
    const recovery = await page.request.get(`${t.origin}/creation-operations/recovery?operationType=notes.page.create&scope=${encodeURIComponent(t.ctx.scope)}`);
    const html = await recovery.text();
    expect(html).toContain('New Page');
    expect(html).toContain('Book “Lore”');
    expect(html).toContain(`/notes/${t.notes('Reloaded')[0].id}`);
    expect(html).not.toContain('Re-enter and verify');
  });
});

// ── R (no metadata / storage unavailable), X, S, T, same owner signing in ──
test('R/X/S/T: Chapter — without browser storage two admitted originals stay distinct candidates; re-entered values are verified exactly; signing in again keeps them', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'localStorage', { configurable: true, get() { throw new Error('storage disabled'); } });
  });
  await withNotes(page, async (t) => {
    t.db.exec("CREATE TRIGGER id05_fail BEFORE INSERT ON notes WHEN NEW.title LIKE 'Boom%' BEGIN SELECT RAISE(ABORT, 'id05 forced failure'); END;");
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Boom one', body: 'exact one\n\t \n' });
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    await expect(t.panel()).toContainText('The original submission did not complete. Retrying it is safe.');
    const first = await t.operationId();
    expect(t.receipt(first)).toMatchObject({ state: 'accepted' });
    expect(t.receipt(first).payload_fingerprint).toEqual(expect.any(String));
    // A second admitted original in the same scope, from another request.
    // WP04A-F3: New Page issuance is exclusive per owner and parent (the
    // first, accepted, refuses it with 409 CREATION_UNRESOLVED), so the
    // second row is seeded below the orchestrator, as one from before that
    // policy would be.
    const csrf = await t.dialog().locator('input[name="_csrf"]').inputValue();
    const refused = await page.request.post(`${t.origin}/creation-operations`, {
      headers: { 'X-CSRF-Token': csrf, Accept: 'application/json' }, data: { operationType: 'notes.page.create', scope: t.ctx.scope },
    });
    expect(refused.status()).toBe(409);
    expect((await refused.json()).code).toBe('CREATION_UNRESOLVED');
    const ownerKey = t.db.prepare('SELECT owner_key FROM creation_operations WHERE operation_id = ?').get(first).owner_key;
    const creation = t.creation.issue({ ownerKey, operationType: 'notes.page.create', targetScope: t.ctx.scope });
    const second = creation.operationId;
    const delivered = await page.request.post(`${t.origin}/notes`, {
      headers: { 'X-CSRF-Token': csrf, Accept: 'application/json', 'Idempotency-Key': creation.ticket },
      form: { chapterId: String(t.chapter.id), title: 'Boom two', content: 'two\n' },
    });
    expect(delivered.status()).toBe(500);
    expect(t.receipt(second).state).toBe('accepted');

    // Signing out and in again: the same owner.
    await page.evaluate(() => {
      const form = document.createElement('form');
      form.method = 'post';
      form.action = '/logout';
      const token = document.querySelector('input[name="_csrf"]');
      if (token) form.append(token.cloneNode());
      document.body.append(form);
      form.submit();
    });
    await page.waitForURL((url) => url.pathname.startsWith('/login'));
    await login(page, t.origin);
    await t.visit('Chapter');
    await expect(t.hint()).toContainText(M.candidatesMany);
    await t.hint().getByRole('button', { name: 'Review submission' }).click();
    const rows = t.panel().locator('[data-creation-candidate]');
    await expect(rows).toHaveCount(2);
    await expect(t.panel().locator(`[data-creation-candidate="${first}"]`)).toHaveCount(1);
    await expect(t.panel().locator(`[data-creation-candidate="${second}"]`)).toHaveCount(1);
    await t.shot('x-chapter-candidates.png', t.dialog());
    await t.panel().locator(`[data-creation-candidate="${first}"] button`).click();
    await expect(t.panel()).toContainText(M.verify);
    await expect(t.action('Verify re-entered values')).toBeVisible();
    // T: changed values are refused, nothing created or bound anew.
    await t.title().fill('Boom one');
    await t.setBody('exact one\n');
    await t.action('Verify re-entered values').click();
    await expect(t.panel()).toContainText(M.mismatch);
    expect(t.receipt(first).state).toBe('accepted');
    expect(t.noteCount()).toBe(2);
    // S: the exact original values complete the original once.
    t.db.exec('DROP TRIGGER id05_fail');
    await t.setBody('exact one\n\t \n');
    await t.action('Verify re-entered values').click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Boom one')).toHaveLength(1);
    expect(t.notes('Boom one')[0].content).toBe('exact one\n\t \n');
    expect(t.receipt(first).state).toBe('committed');
    // The other original stays its own, untouched.
    expect(t.receipt(second).state).toBe('accepted');
    expect(t.notes('Boom two')).toHaveLength(0);
    const verifyKeys = t.creates().slice(1).map((request) => request.key.slice(0, 5));
    expect(verifyKeys.every((prefix) => prefix === 'ccr1.')).toBe(true);
    t.evidence('x-candidates-verify.json', { first: t.receipt(first), second: t.receipt(second), notes: t.notes('Boom one') });
  });
});

// ── U (metadata cleared): an unbound original found only by the listing ──
test('U: Project — with browser metadata cleared, an unbound original is offered, never adopted; it can only be checked or cancelled', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Listed only', body: 'listed', location: 'chapter' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const operationId = await t.operationId();
    await page.evaluate(() => localStorage.clear());
    await t.visit('Project', { reload: true });
    await t.open();
    await expect(t.panel()).toContainText('An earlier submission here was not confirmed.');
    await expect(t.panel().locator(`[data-creation-candidate="${operationId}"]`)).toHaveCount(1);
    // The fresh draft is not attached to it.
    await t.fill({ title: 'Fresh draft', body: 'fresh', location: 'book' });
    await t.panel().locator(`[data-creation-candidate="${operationId}"] button`).click();
    await expect(t.panel()).toContainText(M.mayStillComplete);
    await expect(t.action('Verify re-entered values')).toHaveCount(0);
    await expect(t.action('Retry original submission')).toHaveCount(0);
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    expect(t.receipt(operationId).state).toBe('closed');
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Fresh draft')).toHaveLength(1);
    expect(t.notes('Listed only')).toHaveLength(0);
    expect(t.receipts().filter((row) => row.state === 'committed')).toHaveLength(1);
  });
});

// ── 14: repeated activation and dismissal while issuing and sending ──
test('Chapter — Create while the ticket is being issued, and again while the request is held, sends one issuance and one request; nothing dismisses it', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.fill({ title: 'Pressed often', body: 'often\n' });
    let releaseIssue;
    const issueHeld = new Promise((resolve) => { releaseIssue = resolve; });
    await page.route('**/creation-operations', async (route) => {
      if (route.request().method() === 'POST') await issueHeld;
      return route.fallback();
    }, { times: 1 });
    await t.create().click();
    await expect(t.create()).toBeDisabled();
    await t.title().press('Enter').catch(() => {});
    await page.keyboard.press('Escape');
    await t.close().click({ force: true }).catch(() => {});
    await t.dialog().locator('[data-notes-editor-form]').evaluate((form) => form.requestSubmit());
    await expect(t.dialog()).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(0);
    let releaseCreate;
    const createHeld = new Promise((resolve) => { releaseCreate = resolve; });
    await page.route((url) => url.pathname === '/notes', async (route) => {
      if (route.request().method() === 'POST') await createHeld;
      return route.fallback();
    }, { times: 1 });
    releaseIssue();
    await expect.poll(() => t.creates().length).toBe(1);
    await t.dialog().locator('[data-notes-editor-form]').evaluate((form) => form.requestSubmit());
    await page.keyboard.press('Escape');
    await expect(t.dialog()).toBeVisible();
    releaseCreate();
    await expect(t.dialog()).toBeHidden();
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    expect(t.notes('Pressed often')).toHaveLength(1);
  });
});

// ── Y: native boundaries ──
// WP04A-3: Project Create Note now uses the CodeMirror editor, so, like Book
// and Chapter New Page, it refuses the native fallback even with nothing
// outstanding (the browser would send its LF body CRLF-encoded and unkeyed;
// its route family now requires a key). It supersedes the earlier assertion
// that the legacy native form still created a Note there.
test('Y: Project Create Note refuses its native fallback even with nothing outstanding; Chapter refuses native submission while its editor loads', async ({ page }) => {
  await withNotes(page, async (t) => {
    // Chapter: the editor still loading — refused, nothing sent.
    let releaseChunk;
    const chunkHeld = new Promise((resolve) => { releaseChunk = resolve; });
    await page.route(/\/assets\/notes-editor-codemirror-[^/]+\.js$/, async (route) => { await chunkHeld; await route.fallback(); }, { times: 1 });
    await t.visit('Chapter');
    await t.trigger().click();
    await expect(t.dialog()).toBeVisible();
    await t.title().fill('Native while loading');
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText('Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.');
    await page.waitForTimeout(200);
    expect(t.creates()).toHaveLength(0);
    expect(t.issues()).toHaveLength(0);
    await t.kept();
    await t.restoreFetch();
    releaseChunk();
    await expect(t.dialog().locator('.cm-content')).toBeVisible();

    // Project: nothing outstanding, discovery complete — still refused, with
    // the general message; nothing sent, the draft kept.
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Native Note', body: 'native', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText('Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.');
    await page.waitForTimeout(200);
    await t.kept();
    expect(t.creates()).toHaveLength(0);
    expect(t.notes('Native Note')).toHaveLength(0);
    expect(await t.markdown()).toBe('native');
    await t.restoreFetch();
    // The ordinary keyed Create then creates it once.
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Native Note')).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    expect(t.creates()[0].key).toBeTruthy();
  });
});

// ── 18: responsive recovery UI ──
const VIEWPORTS = [[1280, 900], [390, 800], [320, 640], [1024, 420]];
for (const name of HOSTS) {
  test(`Responsive: ${name} recovery panel stays readable and reachable at every size; keyboard reaches its actions`, async ({ page }) => {
    await withNotes(page, async (t) => {
      for (const [width, height] of VIEWPORTS) {
        await test.step(`${width}×${height}`, async () => {
          await page.setViewportSize({ width, height });
          await t.visit(name);
          await t.open();
          await t.fill({ title: `${name} ${width}`, body: 'responsive body\nline two', location: 'chapter' });
          await t.loseRequest();
          await t.create().click();
          await expect(t.panel()).toContainText(M.unconfirmed);
          await t.title().fill(`${name} ${width} changed`);
          await expect(t.panel()).toContainText(M.changed);
          const overflow = await page.evaluate(() => ({
            doc: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            dialog: (() => { const d = document.querySelector('dialog[open]'); return d ? d.scrollWidth - d.clientWidth : 0; })(),
          }));
          expect(overflow.doc).toBeLessThanOrEqual(0);
          expect(overflow.dialog).toBeLessThanOrEqual(0);
          for (const label of ['Check result', 'Retry original submission', 'Cancel original submission', 'Discard draft']) {
            const control = t.action(label);
            await control.scrollIntoViewIfNeeded();
            const box = await control.boundingBox();
            expect(box, label).not.toBeNull();
            expect(box.x).toBeGreaterThanOrEqual(0);
            expect(box.x + box.width).toBeLessThanOrEqual(width + 1);
            expect(box.y).toBeGreaterThanOrEqual(0);
            expect(box.y + box.height).toBeLessThanOrEqual(height + 1);
            // Nothing covers it (not beneath the editor or the footer).
            const hit = await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.closest('button')?.textContent?.trim() ?? null, { x: box.x + box.width / 2, y: box.y + box.height / 2 });
            expect(hit, label).toBe(label);
          }
          await t.shot(`responsive-${name.toLowerCase()}-${width}x${height}.png`, page);
          // Keyboard: focus the primary action and press it.
          await t.action('Check result').focus();
          await expect(t.action('Check result')).toBeFocused();
          await page.keyboard.press('Enter');
          await expect(t.panel()).toContainText(M.notReceived);
          // The source stays editable beside the panel.
          if (name !== 'Project') {
            await t.dialog().locator('.cm-content').click();
            await page.keyboard.press('Control+End');
            await page.keyboard.type('!');
            expect(await t.markdown()).toBe('responsive body\nline two!');
          }
          await t.action('Cancel original submission').click();
          await expect(t.panel()).toContainText(M.closed);
          await t.close().click();
          if (await t.confirmation.isVisible()) await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
          await expect(t.dialog()).toBeHidden();
        });
      }
      expect(t.noteCount()).toBe(2);
      expect(t.consoleErrors.filter((text) => !/ERR_CONNECTION_RESET|Failed to load resource/.test(text))).toEqual([]);
    });
  });
}

// ── ID-Notes-F1 (N-F1): Review changes hands the newer draft over only once
// the receiving Edit Page dialog has acquired it; every failure keeps it ──

const F1 = {
  reviewFailed: 'The created Page could not be opened for review. Your newer changes are still here and have not been saved.',
  discoveryUnavailable: 'CreatorCrate could not check for earlier submissions here, so one may still complete.',
  discoveryPending: 'Checking for earlier submissions here before sending anything.',
  nativeUnchecked: 'This browser cannot send the submission from here, so nothing was sent this time. Earlier submissions here could not be checked, and one may still complete. Your draft is kept here.',
  nativeUnresolved: 'This browser cannot send the submission from here, so nothing was sent this time. The earlier submission may still have completed: check its result before submitting again. Your draft is kept here.',
};

// The whole newer draft of the creation dialog, as its own owners hold it.
async function heldDraft(t) {
  return t.dialog().locator('[data-notes-editor-form]').evaluate((form) => ({
    title: form.querySelector('[name="title"]').value,
    markdown: form.__creatorCrateNotesEditor.getMarkdown(),
    connections: form.querySelector('[data-note-connections]')?.__creatorCrateNoteConnections?.getState?.() ?? null,
    location: form.querySelector('#note-location-target')?.value ?? null,
  }));
}

// A created original A (answer lost, then Check result) beside a newer draft
// B that also changes Connections and (Project) the Note location.
async function createdBesideNewer(t, page, name) {
  const original = await lostThenChanged(t, page, {
    title: `${name} original A`, body: 'Exact original A\n',
    changedTitle: `${name} draft B`, changedBody: 'Exact newer draft B\n\tkept  \n',
  });
  await t.chooseAsset(t.assetId);
  if (name === 'Project') await t.chooseLocation('Book: Lore (direct Pages)');
  await t.action('Check result').click();
  await expect(t.panel()).toContainText(M.createdChanged);
  await expect(t.action('Review changes')).toBeVisible();
  return { original, draft: await heldDraft(t) };
}

// After a failed handoff: the source is back with the whole draft, the
// original unchanged, Review retryable, nothing sent or saved.
async function expectHandoffKept(t, { original, draft }, label) {
  await expect(t.dialog()).toBeVisible();
  await expect(t.editDialog).toHaveCount(0);
  // Nothing asks to discard anything: the given-up dialog owned nothing.
  await expect(t.confirmation).toBeHidden();
  await expect(t.dialog().locator('[data-dialog-status]')).toHaveText(F1.reviewFailed);
  await expect(t.action('Review changes')).toBeVisible();
  await expect(t.panel()).toContainText(M.createdChanged);
  const now = await heldDraft(t);
  expect(now, label).toEqual(draft);
  const [saved] = t.notes(original.title);
  expect(saved, label).toEqual(original);
  expect(t.notes(draft.title), label).toHaveLength(0);
  expect(t.revisions(original.id), label).toBe(0);
  expect(t.assetLinks(original.id), label).toEqual([]);
  expect(t.creates(), label).toHaveLength(1);
  expect(t.issues(), label).toHaveLength(1);
  expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${original.id}`), label).toHaveLength(0);
  expect(t.noteCount(), label).toBe(3);
  return now;
}

async function expectReviewThenSave(t, { original, draft }, name) {
  await t.action('Review changes').click();
  const edit = t.editDialog;
  await expect(edit).toBeVisible();
  await expect(t.dialog()).toBeHidden();
  await expect(edit.locator('[data-note-creation-review-notice]')).toContainText(M.reviewNotice);
  await expect(edit.locator('[name="title"]')).toHaveValue(draft.title);
  const form = edit.locator('[data-notes-editor-form]');
  expect(esc(await form.evaluate((node) => node.__creatorCrateNotesEditor.getMarkdown()))).toBe(esc(draft.markdown));
  if (draft.connections?.assetIds?.length) await expect(edit.locator(`#note-assets-form input[value="${t.assetId}"]`)).toBeChecked();
  expect(t.revisions(original.id)).toBe(0);
  await edit.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(edit).toBeHidden();
  const [saved] = t.notes(draft.title);
  expect(saved.id).toBe(original.id);
  expect(esc(saved.content)).toBe(esc(draft.markdown));
  expect(saved.chapter_id).toBe(original.chapter_id); // never silently moved
  expect(saved.book_id).toBe(original.book_id);
  if (draft.connections?.assetIds?.length) expect(t.assetLinks(original.id)).toEqual([t.assetId]);
  expect(t.revisions(original.id)).toBe(1);
  expect(t.noteCount()).toBe(3);
  expect(t.creates()).toHaveLength(1);
  expect(t.issues()).toHaveLength(1);
  expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${original.id}`)).toHaveLength(1);
  return saved;
}

// Rewrites (or fails) the created Page's next GET /notes/:id read.
async function routeReviewRead(t, noteId, handle) {
  await t.page.route((url) => url.pathname === `/notes/${noteId}`, async (route) => {
    if (route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
    return handle(route);
  }, { times: 1 });
}

test('N-F1: Project — every failed Review changes handoff keeps the newer draft, the created original and Review; a single retried handoff then succeeds and Save updates that Note', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withNotes(page, async (t) => {
    await t.visit('Project');
    const kept = await createdBesideNewer(t, page, 'Project');
    const reads = () => t.requests.filter((r) => r.method === 'GET' && r.path === `/notes/${kept.original.id}` && r.type === 'fetch').length;
    const outcomes = {};

    // A: the receiving host answers its supported refusal (null).
    await page.evaluate(() => {
      const ctrl = document.querySelector('[data-project-related-note-editor]').__creatorCrateProjectRelatedNoteEditor;
      ctrl.__beginReview = ctrl.beginReview;
      ctrl.beginReview = () => null;
    });
    await t.action('Review changes').click();
    outcomes.refusal = await expectHandoffKept(t, kept, 'A refusal');
    await page.evaluate(() => {
      const ctrl = document.querySelector('[data-project-related-note-editor]').__creatorCrateProjectRelatedNoteEditor;
      ctrl.beginReview = ctrl.__beginReview;
    });

    // B: GET /notes/:id fails.
    await routeReviewRead(t, kept.original.id, (route) => route.abort('connectionreset'));
    await t.action('Review changes').click();
    outcomes.readFailed = await expectHandoffKept(t, kept, 'B read failed');

    // C: an unreadable answer.
    await routeReviewRead(t, kept.original.id, (route) => route.fulfill({ status: 200, contentType: 'application/json', body: '{"page":1}' }));
    await t.action('Review changes').click();
    outcomes.unreadable = await expectHandoffKept(t, kept, 'C unreadable');

    // D: required Edit markup missing (no saved baseline).
    await routeReviewRead(t, kept.original.id, async (route) => {
      const response = await route.fetch();
      const html = (await response.text()).replace(/<script[^>]*data-note-dialog-baseline[^>]*>[\s\S]*?<\/script>/, '');
      return route.fulfill({ response, body: html });
    });
    await t.action('Review changes').click();
    outcomes.markupMissing = await expectHandoffKept(t, kept, 'D markup missing');

    // F: the receiving editor has no source to own the body, so it cannot
    // acquire the draft: the opened Edit dialog is given up.
    await routeReviewRead(t, kept.original.id, async (route) => {
      const response = await route.fetch();
      const html = (await response.text()).replace('data-notes-editor-source', 'data-notes-editor-source-missing');
      return route.fulfill({ response, body: html });
    });
    await t.action('Review changes').click();
    outcomes.notAcquired = await expectHandoffKept(t, kept, 'F not acquired');

    // E: the receiving host is replaced (detached) while the read is held.
    let releaseRead;
    const readHeld = new Promise((resolve) => { releaseRead = resolve; });
    await routeReviewRead(t, kept.original.id, async (route) => { await readHeld; return route.fallback(); });
    await t.action('Review changes').click();
    await expect.poll(reads).toBe(6);
    await page.evaluate(() => {
      const host = document.querySelector('[data-project-related-note-editor]');
      window.__detachedHost = { host, parent: host.parentNode, next: host.nextSibling };
      host.remove();
    });
    releaseRead();
    await page.waitForTimeout(400);
    await page.evaluate(() => {
      const { host, parent, next } = window.__detachedHost;
      parent.insertBefore(host, next);
    });
    await expect(t.editDialog).toHaveCount(0);
    outcomes.hostReplaced = await heldDraft(t);
    expect(outcomes.hostReplaced).toEqual(kept.draft);
    expect(t.revisions(kept.original.id)).toBe(0);
    expect(t.creates()).toHaveLength(1);
    await expect(t.dialog().locator('[data-dialog-status]')).toHaveText(F1.reviewFailed);
    // Back in front as the dialog it was (modal again): the detached dialog
    // lost its modal state, so it is closed natively (its draft is retained).
    if (await t.dialog().evaluate((node) => node.open)) await t.dialog().evaluate((node) => node.close());
    await expect(t.dialog()).toBeHidden();
    await t.hint().getByRole('button', { name: 'Review submission' }).click();
    await expect(t.action('Review changes')).toBeVisible();
    expect(await heldDraft(t)).toEqual(kept.draft);

    // H: repeated activation while the read is held makes one handoff.
    let releaseSecond;
    const secondHeld = new Promise((resolve) => { releaseSecond = resolve; });
    await routeReviewRead(t, kept.original.id, async (route) => { await secondHeld; return route.fallback(); });
    const before = reads();
    await t.action('Review changes').click();
    await expect.poll(reads).toBe(before + 1);
    await t.action('Review changes').click();
    await page.evaluate((key) => {
      const session = window.__creatorCrateCreationOperations.sessions.get(key);
      session.reviewChanges();
      session.reviewChanges();
    }, `notes:${t.ctx.scope}`);
    releaseSecond();
    // I + J: that handoff succeeds; only then is the original completed.
    const edit = t.editDialog;
    await expect(edit).toBeVisible();
    expect(reads() - before).toBe(1);
    await expect(page.locator('#note-edit-dialog')).toHaveCount(1);
    await expect(page.locator('#project-note-create-dialog')).toHaveCount(0);
    await expect(edit.locator('[name="title"]')).toHaveValue(kept.draft.title);
    expect(esc(await edit.locator('[data-notes-editor-form]').evaluate((node) => node.__creatorCrateNotesEditor.getMarkdown()))).toBe(esc(kept.draft.markdown));
    await expect(edit.locator(`#note-assets-form input[value="${t.assetId}"]`)).toBeChecked();
    await expect(edit.locator('#note-move-target')).toHaveValue(`book:${t.book.id}`);
    await expect(edit.locator('[data-note-creation-review-placement]')).toContainText('Saving does not move the Page');
    await expect(t.feedback).toContainText('Note “Project original A”');
    expect(t.revisions(kept.original.id)).toBe(0);
    await edit.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(edit).toBeHidden();
    const [saved] = t.notes(kept.draft.title);
    expect(saved.id).toBe(kept.original.id);
    expect(esc(saved.content)).toBe(esc(kept.draft.markdown));
    expect(saved.chapter_id).toBe(t.chapter.id);
    expect(t.assetLinks(kept.original.id)).toEqual([t.assetId]);
    expect(t.projectLinks(kept.original.id)).toEqual([t.project.id]);
    expect(t.revisions(kept.original.id)).toBe(1);
    expect(t.noteCount()).toBe(3);
    expect(t.creates()).toHaveLength(1);
    expect(t.issues()).toHaveLength(1);
    await expect(page.locator('[data-project-related-notes-region]')).toContainText(kept.draft.title);
    // The next Create is a fresh one.
    await t.open();
    await expect(t.title()).toHaveValue('');
    await expect(t.panel()).toBeHidden();
    await t.close().click();
    t.evidence('f1-project-review-handoff.json', {
      draft: kept.draft, outcomes, saved, revisions: t.revisions(kept.original.id), receipts: t.receipts(),
      reviewReads: reads(), creates: t.creates().length, issues: t.issues().length,
    });
    await t.kept();
  });
});

test('N-F1: Chapter — a failed read and an Edit Page dialog that cannot acquire the draft both keep New Page and its draft; the retry hands it over; Save updates that Page', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withNotes(page, async (t) => {
    await t.visit('Chapter');
    const kept = await createdBesideNewer(t, page, 'Chapter');
    await routeReviewRead(t, kept.original.id, (route) => route.abort('connectionreset'));
    await t.action('Review changes').click();
    const readFailed = await expectHandoffKept(t, kept, 'B read failed');
    await routeReviewRead(t, kept.original.id, async (route) => {
      const response = await route.fetch();
      const html = (await response.text()).replace('data-notes-editor-source', 'data-notes-editor-source-missing');
      return route.fulfill({ response, body: html });
    });
    await t.action('Review changes').click();
    const notAcquired = await expectHandoffKept(t, kept, 'F not acquired');
    await expect(page.locator('[data-note-creation-review] dialog')).toHaveCount(0);
    const saved = await expectReviewThenSave(t, kept, 'Chapter');
    await expect(page.locator('.notes-chapter-pages .notes-page-nav-link', { hasText: kept.draft.title })).toHaveCount(1);
    t.evidence('f1-chapter-review-handoff.json', { draft: kept.draft, readFailed, notAcquired, saved, receipts: t.receipts() });
    await t.kept();
  });
});

test('N-F1: Book — a refused read keeps the draft; the retry hands it over and Save keeps the Page where it is', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    const original = await lostThenChanged(t, page, {
      title: 'Book original A', body: 'Book A\n', changedTitle: 'Book draft B', changedBody: 'Book B\n',
    });
    await t.action('Check result').click();
    await expect(t.action('Review changes')).toBeVisible();
    const draft = await heldDraft(t);
    await routeReviewRead(t, original.id, (route) => route.fulfill({ status: 500, contentType: 'text/html', body: '<html>boom</html>' }));
    await t.action('Review changes').click();
    await expectHandoffKept(t, { original, draft }, 'Book read refused');
    const saved = await expectReviewThenSave(t, { original, draft }, 'Book');
    expect(saved.book_id).toBe(t.book.id);
    t.evidence('f1-book-review-handoff.json', { draft, saved, revisions: t.revisions(original.id) });
  });
});

// ── ID-Notes-F1 (N-F2): the native fallback and new operations wait for an
// authoritative recovery discovery; a genuinely held original ──

// The original's keyed delivery held inside the server before admission;
// then the browser forgets it (metadata cleared, unless kept) and reloads
// with the owner-scoped listing unavailable.
async function heldThenForgotten(t, page, { clear = true } = {}) {
  await t.visit('Project');
  await t.open();
  await t.fill({ title: 'Delayed original', body: 'original', location: 'chapter' });
  const held = await holdOriginal(t, page, 'Delayed original');
  const originalId = await t.operationId();
  if (clear) await page.evaluate(() => localStorage.clear());
  await page.route(/\/creation-operations\?/, (route) => route.abort('connectionreset'));
  await t.visit('Project', { reload: true });
  await t.open();
  return { held, originalId };
}

test('N-F2 (exact reproduction): discovery unavailable after a reload with metadata cleared — no unkeyed or new keyed POST; the held original is recovered and creates at most one Note', async ({ page }) => {
  await withNotes(page, async (t) => {
    const { held, originalId } = await heldThenForgotten(t, page);
    await expect(t.panel()).toContainText(F1.discoveryUnavailable);
    await expect(t.action('Check for earlier submissions')).toBeVisible();
    await expect(t.hint()).toBeHidden();
    await t.fill({ title: 'Newer native', body: 'newer', location: 'chapter' });
    const draft = await heldDraft(t);
    // The native fallback refuses: nothing sent, no navigation.
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnchecked);
    await page.waitForTimeout(300);
    await t.kept();
    expect(t.creates()).toHaveLength(1); // the held original's own keyed POST only
    expect(t.creates().filter((r) => r.key === null)).toHaveLength(0);
    expect(await heldDraft(t)).toEqual(draft);
    // The enhanced path refuses too: no new ticket, no new key.
    await t.restoreFetch();
    await t.create().click();
    await expect(t.panel()).toContainText(F1.discoveryUnavailable);
    await page.waitForTimeout(200);
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    const beforeRetry = { notes: t.noteCount(), receipt: t.receipt(originalId), receipts: t.receipts().length };
    expect(beforeRetry.receipt.state).toBe('issued');
    await t.shot('f1-n-f2-discovery-unavailable.png', t.dialog());
    // F: discovery retried once it can be: the unbound original is offered.
    await page.unroute(/\/creation-operations\?/);
    await t.action('Check for earlier submissions').click();
    await expect(t.panel().locator(`[data-creation-candidate="${originalId}"]`)).toHaveCount(1);
    await t.panel().locator(`[data-creation-candidate="${originalId}"] button`).click();
    await expect(t.panel()).toContainText(M.mayStillComplete);
    await expect(t.action('Verify re-entered values')).toHaveCount(0);
    // Still no shortcut natively while it is unresolved.
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnresolved);
    await t.restoreFetch();
    // Releasing the held original creates exactly it.
    held.gate.release();
    expect(await held.gate.finished).toBe(201);
    await t.action('Check result').click();
    await expect(t.panel()).toContainText(M.createdChanged);
    const after = {
      original: t.notes('Delayed original'), newer: t.notes('Newer native'), noteCount: t.noteCount(),
      receipts: t.receipts().map((r) => ({ id: r.operation_id, state: r.state })),
      identity: t.identity(t.notes('Delayed original')[0]?.id),
      creates: t.creates().map((r) => ({ keyed: Boolean(r.key) })), issues: t.issues().length,
    };
    expect(after.original).toHaveLength(1);
    expect(after.newer).toHaveLength(0);
    expect(after.noteCount).toBe(3);
    expect(after.receipts).toEqual([{ id: originalId, state: 'committed' }]);
    expect(after.identity.operation_id).toBe(originalId);
    expect(after.issues).toBe(1);
    expect(await heldDraft(t)).toEqual(draft);
    t.evidence('f1-native-after-undiscovered-original.json', { beforeRetry, after });
  });
});

test('N-F2 K: Close wins over the held original after discovery recovers it; the late original cannot create; the newer draft is then created under a new key', async ({ page }) => {
  await withNotes(page, async (t) => {
    const { held, originalId } = await heldThenForgotten(t, page);
    await t.fill({ title: 'After close', body: 'after', location: 'chapter' });
    await page.unroute(/\/creation-operations\?/);
    await t.action('Check for earlier submissions').click();
    await t.panel().locator(`[data-creation-candidate="${originalId}"] button`).click();
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    expect(t.receipt(originalId).state).toBe('closed');
    held.gate.release();
    expect(await held.gate.finished).toBe(409);
    expect(t.notes('Delayed original')).toHaveLength(0);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    const created = t.notes('After close');
    expect(created).toHaveLength(1);
    expect(t.notes('Delayed original')).toHaveLength(0);
    expect(t.receipt(originalId).state).toBe('closed');
    expect(t.creates().at(-1).key).toBeTruthy();
    expect(t.creates().at(-1).key).not.toBe(t.creates()[0].key);
    t.evidence('f1-close-wins-after-discovery.json', { closed: t.receipt(originalId), receipts: t.receipts(), created });
  });
});

test('N-F2 B/C/E/F: metadata kept, browser storage unavailable and a malformed listing each refuse both paths; each retry recovers the held original; it creates only itself', async ({ page }) => {
  await withNotes(page, async (t) => {
    // B: metadata present, listing unavailable.
    const { held, originalId } = await heldThenForgotten(t, page, { clear: false });
    await expect(t.panel()).toContainText(F1.discoveryUnavailable);
    await t.fill({ title: 'Kept metadata', body: 'kept', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnchecked);
    await t.restoreFetch();
    await t.create().click();
    await page.waitForTimeout(200);
    expect(t.issues()).toHaveLength(1);
    await page.unroute(/\/creation-operations\?/);
    await t.action('Check for earlier submissions').click();
    // The stored, unbound original is adopted (Check and Cancel only).
    await expect(t.panel()).toContainText(M.mayStillComplete);
    await expect(t.action('Cancel original submission')).toBeVisible();
    expect(await t.operationId()).toBe(originalId);

    // C + E: storage unavailable and a malformed listing answer.
    await page.addInitScript(() => {
      Object.defineProperty(window, 'localStorage', { configurable: true, get() { throw new Error('storage disabled'); } });
    });
    await page.route(/\/creation-operations\?/, (route) => route.fulfill({ status: 200, contentType: 'application/json', body: '{"status":"ok"}' }));
    await t.visit('Project', { reload: true });
    await t.open();
    await expect(t.panel()).toContainText(F1.discoveryUnavailable);
    await t.fill({ title: 'No storage', body: 'none', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnchecked);
    await t.restoreFetch();
    await t.create().click();
    await page.waitForTimeout(200);
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    await page.unroute(/\/creation-operations\?/);
    await t.action('Check for earlier submissions').click();
    // H: the unbound original, discovered server-side only, is offered.
    await expect(t.panel().locator(`[data-creation-candidate="${originalId}"]`)).toHaveCount(1);
    held.gate.release();
    expect(await held.gate.finished).toBe(201);
    expect(t.notes('Delayed original')).toHaveLength(1);
    expect(t.notes('Kept metadata')).toHaveLength(0);
    expect(t.notes('No storage')).toHaveLength(0);
    expect(t.noteCount()).toBe(3);
    expect(t.receipts().map((r) => r.state)).toEqual(['committed']);
    t.evidence('f1-unavailable-discovery-variants.json', { receipts: t.receipts(), notes: t.noteCount(), creates: t.creates().length, issues: t.issues().length });
  });
});

test('N-F2 D/M: a Create pressed while discovery is pending waits for it, then creates once; the native fallback refuses while it is pending', async ({ page }) => {
  await withNotes(page, async (t) => {
    let releaseListing;
    const listingHeld = new Promise((resolve) => { releaseListing = resolve; });
    await page.route(/\/creation-operations\?/, async (route) => { await listingHeld; return route.fallback(); }, { times: 1 });
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Pressed early', body: 'early', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnchecked);
    await t.restoreFetch();
    await t.create().click();
    await expect(t.panel()).toContainText(F1.discoveryPending);
    await page.waitForTimeout(200);
    expect(t.issues()).toHaveLength(0);
    expect(t.creates()).toHaveLength(0);
    releaseListing();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Pressed early')).toHaveLength(1);
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    expect(t.creates()[0].key).toBeTruthy();
    // M: the next, clean creation is ordinary (discovery already complete).
    await t.open();
    await t.fill({ title: 'Clean second', body: 'clean', location: 'chapter' });
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('Clean second')).toHaveLength(1);
    expect(t.issues()).toHaveLength(2);
  });
});

test('N-F2 G: several unresolved originals found only server-side stay distinct candidates and refuse the native fallback until each is resolved', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'First lost', body: 'First lost', location: 'chapter' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const ids = [await t.operationId()];
    // ID-Notes-F2: an offered original fences ordinary Create, so the second
    // earlier operation is issued by another page (its form never sent).
    ids.push(await issueElsewhere(t, page));
    await page.evaluate(() => localStorage.clear());
    await t.visit('Project', { reload: true });
    await t.open();
    for (const id of ids) await expect(t.panel().locator(`[data-creation-candidate="${id}"]`)).toHaveCount(1);
    expect(await t.operationId()).toBeNull();
    await t.fill({ title: 'Native beside candidates', body: 'x', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText(F1.nativeUnresolved);
    await t.restoreFetch();
    expect(t.creates().filter((r) => r.key === null)).toHaveLength(0);
    for (const id of ids) {
      await t.panel().locator(`[data-creation-candidate="${id}"] button`).click();
      await t.action('Cancel original submission').click();
      await expect(t.panel()).toContainText(M.closed);
      expect(t.receipt(id).state).toBe('closed');
      // The recovered result is dismissed before the next candidate is chosen.
      await t.action('Dismiss').click();
    }
    // Both fenced. WP04A-3: the native fallback stays refused (CodeMirror,
    // key required), now with the general message; the intentional creation
    // goes through the ordinary keyed Create.
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText('Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.');
    await t.restoreFetch();
    expect(t.creates().filter((r) => r.key === null)).toHaveLength(0);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.creates().at(-1).key).toBeTruthy();
    expect(t.notes('Native beside candidates')).toHaveLength(1);
    expect(t.notes('First lost')).toHaveLength(0);
    expect(t.notes('Second lost')).toHaveLength(0);
    t.evidence('f1-several-candidates.json', { receipts: t.receipts().map((r) => ({ id: r.operation_id, state: r.state })), notes: t.noteCount() });
  });
});

// WP04A-3: the intentional new creation is the keyed Create; the native
// fallback of the CodeMirror Create Note is refused (general message).
test('N-F2 J: an original that committed before any recovery is history; the next creation is an intentional new one', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Project');
    await t.open();
    await t.fill({ title: 'Committed first', body: 'c', location: 'chapter' });
    const held = await holdOriginal(t, page, 'Committed first');
    held.gate.release();
    expect(await held.gate.finished).toBe(201);
    await page.evaluate(() => localStorage.clear());
    await t.visit('Project', { reload: true });
    await t.open();
    await expect(t.panel()).toBeHidden();
    await t.fill({ title: 'Intentional second', body: 'i', location: 'chapter' });
    await t.dropFetch();
    await t.create().click();
    await expect(t.errorText()).toHaveText('Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.');
    await t.restoreFetch();
    expect(t.creates().filter((r) => r.key === null)).toHaveLength(0);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.creates().at(-1).key).toBeTruthy();
    expect(t.notes('Committed first')).toHaveLength(1);
    expect(t.notes('Intentional second')).toHaveLength(1);
    expect(t.receipts().map((r) => r.state)).toEqual(['committed', 'committed']);
  });
});

test('N-F2 layout: the discovery-unavailable panel stays readable at 320px and its retry is reachable and operable by keyboard', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  await withNotes(page, async (t) => {
    await page.route(/\/creation-operations\?/, (route) => route.abort('connectionreset'), { times: 1 });
    await t.visit('Project');
    await t.open();
    await expect(t.panel()).toContainText(F1.discoveryUnavailable);
    await expect(t.panel()).toHaveAttribute('role', 'status');
    const fits = await t.dialog().evaluate((dialog) => {
      const panel = dialog.querySelector('[data-creation-recovery]');
      const box = panel.getBoundingClientRect();
      return { overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth, right: box.right, width: window.innerWidth };
    });
    expect(fits.overflow).toBeLessThanOrEqual(0);
    expect(fits.right).toBeLessThanOrEqual(fits.width);
    const retry = t.action('Check for earlier submissions');
    // Backward from Create (the panel sits just ahead of the footer); the
    // editor keeps Tab for itself.
    await t.create().focus();
    let reached = false;
    for (let n = 0; n < 12 && !reached; n += 1) {
      await page.keyboard.press('Shift+Tab');
      reached = await retry.evaluate((node) => node === document.activeElement);
    }
    expect(reached).toBe(true);
    await t.shot('f1-n-f2-discovery-unavailable-320.png', t.dialog());
    await page.keyboard.press('Enter');
    await expect(t.panel()).toBeHidden();
    await t.fill({ title: 'After keyboard retry', body: 'k', location: 'chapter' });
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('After keyboard retry')).toHaveLength(1);
  });
});

// ── ID-Notes-F2: offered unresolved operations fence ordinary Create ──
const F2 = {
  fenced: 'Resolve the earlier submission before creating another.',
};

// A held original A, then a reload with browser metadata cleared: discovery
// succeeds and offers A only as a server-side issued candidate.
// An operation issued for this scope by another page (its form never sent).
async function issueElsewhere(t, page) {
  const csrf = await t.dialog().locator('input[name="_csrf"]').inputValue();
  const issued = await page.request.post(`${t.origin}/creation-operations`, {
    headers: { 'X-CSRF-Token': csrf, Accept: 'application/json' }, data: { operationType: t.ctx.type, scope: t.ctx.scope },
  });
  // WP04A-F3: New Page issuance is exclusive per owner and parent, so beside
  // an unresolved operation the other page's issuance is refused (typed 409);
  // its row is then seeded below the orchestrator, as one from before that
  // policy (or from the other page before this one's) would be.
  if (issued.status() === 409) {
    expect((await issued.json()).code).toBe('CREATION_UNRESOLVED');
    const { owner_key: ownerKey } = t.db.prepare('SELECT owner_key FROM creation_operations WHERE target_scope = ? LIMIT 1').get(t.ctx.scope);
    return t.creation.issue({ ownerKey, operationType: t.ctx.type, targetScope: t.ctx.scope }).operationId;
  }
  expect(issued.status()).toBe(201);
  return (await issued.json()).creation.operationId;
}

async function heldThenOffered(t, page, host, draft) {
  await t.visit(host);
  await t.open();
  await t.fill(draft);
  const held = await holdOriginal(t, page, draft.title);
  const originalId = await t.operationId();
  await page.evaluate(() => localStorage.clear());
  await t.visit(host, { reload: true });
  await t.open();
  await expect(t.panel().locator(`[data-creation-candidate="${originalId}"]`)).toHaveCount(1);
  expect(await t.operationId()).toBeNull();
  expect(t.receipt(originalId).state).toBe('issued');
  return { held, originalId };
}

test('N-Notes-F2 (exact reproduction): Project — ordinary Create beside an offered issued original is refused; releasing the original creates exactly one Note and keeps draft B', async ({ page }) => {
  await withNotes(page, async (t) => {
    const { held, originalId } = await heldThenOffered(t, page, 'Project', { title: 'F2 original A', body: 'Original source A', location: 'chapter', asset: true });
    await t.fill({ title: 'F2 current B', body: 'Distinct source B', location: 'book' });
    const draftB = await heldDraft(t);
    const before = { issues: t.issues().length, creates: t.creates().length, notes: t.noteCount(), receipt: t.receipt(originalId) };
    await t.create().click();
    await expect(t.panel()).toContainText(F2.fenced);
    await t.create().click();
    await page.waitForTimeout(700);
    const refused = {
      issues: t.issues().length,
      creates: t.creates().length,
      receipt: t.receipt(originalId),
      receipts: t.receipts(),
      notesA: t.notes('F2 original A'),
      notesB: t.notes('F2 current B'),
      draft: await heldDraft(t),
      panel: await t.panel().innerText(),
      dialogOpen: await t.dialog().isVisible(),
    };
    expect(refused.issues).toBe(before.issues);
    expect(refused.issues).toBe(1);
    expect(refused.creates).toBe(1);
    expect(refused.receipt.state).toBe('issued');
    expect(refused.receipts).toHaveLength(1);
    expect(refused.notesA).toHaveLength(0);
    expect(refused.notesB).toHaveLength(0);
    expect(refused.draft).toEqual(draftB);
    expect(refused.dialogOpen).toBe(true);
    await t.kept();
    // The recovery actions stay offered; layout and keyboard at 320px.
    await page.setViewportSize({ width: 320, height: 720 });
    const review = t.panel().locator(`[data-creation-candidate="${originalId}"] button`);
    await expect(review).toBeVisible();
    await expect(t.link('All submissions')).toBeVisible();
    const fits = await t.panel().evaluate((node) => ({ overflow: node.scrollWidth - node.clientWidth, right: node.getBoundingClientRect().right, width: window.innerWidth }));
    expect(fits.overflow).toBeLessThanOrEqual(0);
    expect(fits.right).toBeLessThanOrEqual(fits.width);
    await t.shot('f2-fenced-candidate-320.png', t.dialog());
    await t.create().focus();
    let reached = false;
    for (let n = 0; n < 12 && !reached; n += 1) {
      await page.keyboard.press('Shift+Tab');
      reached = await review.evaluate((node) => node === document.activeElement);
    }
    expect(reached).toBe(true);
    await page.setViewportSize({ width: 1280, height: 720 });

    held.gate.release();
    const originalStatus = await held.gate.finished;
    expect(originalStatus).toBe(201);
    const noteA = t.notes('F2 original A');
    expect(noteA).toHaveLength(1);
    expect(t.notes('F2 current B')).toHaveLength(0);
    expect(t.noteCount()).toBe(before.notes + 1);
    // Recover the original result through the established workflow (keyboard).
    await review.focus();
    await page.keyboard.press('Enter');
    await expect(t.panel()).toContainText(M.createdChanged);
    await expect(t.action('Review changes')).toBeVisible();
    expect(await heldDraft(t)).toEqual(draftB);
    // Still no separate creation: an explicit choice is required.
    await t.create().click();
    await page.waitForTimeout(300);
    const after = {
      originalStatus,
      issues: t.issues().length,
      creates: t.creates().length,
      receipts: t.receipts(),
      noteA: noteA[0],
      identity: t.identity(noteA[0].id),
      chapterPages: t.chapterPages(),
      assetLinks: t.assetLinks(noteA[0].id),
      projectLinks: t.projectLinks(noteA[0].id),
      notesB: t.notes('F2 current B'),
      draft: await heldDraft(t),
    };
    t.evidence('f2-exact-reproduction.json', { originalId, before, refused, after });
    expect(after.issues).toBe(1);
    expect(after.creates).toBe(1);
    expect(after.receipts).toHaveLength(1);
    expect(after.receipts[0]).toMatchObject({ operation_id: originalId, state: 'committed', operation_type: 'notes.project-note.create', target_scope: `project:${t.project.id}` });
    expect(after.receipts[0].payload_fingerprint).toMatch(/^[0-9a-f]{64}$/);
    expect(JSON.parse(after.receipts[0].result_refs)).toEqual([{ kind: 'note', id: noteA[0].id, key: originalId }]);
    expect(after.identity).toEqual({ note_id: noteA[0].id, operation_id: originalId });
    expect(after.noteA).toMatchObject({ title: 'F2 original A', content: 'Original source A', chapter_id: t.chapter.id });
    expect(after.chapterPages.map((p) => p.title)).toContain('F2 original A');
    expect(after.assetLinks).toEqual([t.assetId]);
    expect(after.projectLinks).toEqual([t.project.id]);
    expect(after.notesB).toHaveLength(0);
    expect(after.draft).toEqual(draftB);
  });
});

test('N-Notes-F2 K/L: Chapter — Close the offered original before its held request arrives; the late original creates nothing; Create B then starts a fresh identity', async ({ page }) => {
  await withNotes(page, async (t) => {
    const { held, originalId } = await heldThenOffered(t, page, 'Chapter', { title: 'F2 chapter A', body: 'chapter A\n' });
    await t.title().fill('F2 chapter B');
    await t.setBody('chapter B\n');
    const draftB = await heldDraft(t);
    await t.create().click();
    await expect(t.panel()).toContainText(F2.fenced);
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    expect(await heldDraft(t)).toEqual(draftB);
    await t.panel().locator(`[data-creation-candidate="${originalId}"] button`).click();
    await expect(t.panel()).toContainText(M.mayStillComplete);
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    expect(t.receipt(originalId).state).toBe('closed');
    held.gate.release();
    expect(await held.gate.finished).toBe(409);
    expect(t.notes('F2 chapter A')).toHaveLength(0);
    // Resolution itself sent nothing new.
    expect(t.issues()).toHaveLength(1);
    expect(await heldDraft(t)).toEqual(draftB);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    const created = t.notes('F2 chapter B');
    expect(created).toHaveLength(1);
    expect(created[0].content).toBe('chapter B\n');
    expect(t.issues()).toHaveLength(2);
    const fresh = t.receipts().find((r) => r.operation_id !== originalId);
    expect(fresh).toMatchObject({ state: 'committed' });
    expect(t.identity(created[0].id)).toEqual({ note_id: created[0].id, operation_id: fresh.operation_id });
    expect(t.receipt(originalId).state).toBe('closed');
    t.evidence('f2-chapter-close-then-create.json', { originalId, receipts: t.receipts(), created, identity: t.identity(created[0].id) });
  });
});

test('N-Notes-F2 E: Book — with two offered originals, resolving one does not allow a new creation; after both are closed Create works once', async ({ page }) => {
  await withNotes(page, async (t) => {
    await t.visit('Book');
    await t.open();
    await t.fill({ title: 'F2 book lost one', body: 'one\n' });
    await t.loseRequest();
    await t.create().click();
    await expect(t.panel()).toContainText(M.unconfirmed);
    const ids = [await t.operationId()];
    // A second earlier operation, issued from another page (never sent).
    ids.push(await issueElsewhere(t, page));
    await page.evaluate(() => localStorage.clear());
    await t.visit('Book', { reload: true });
    await t.open();
    for (const id of ids) await expect(t.panel().locator(`[data-creation-candidate="${id}"]`)).toHaveCount(1);
    await t.fill({ title: 'F2 book B', body: 'book B\n' });
    const draftB = await heldDraft(t);
    await t.create().click();
    await expect(t.panel()).toContainText(F2.fenced);
    // Page-issued requests only (the other page's issuance is not counted).
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    await t.panel().locator(`[data-creation-candidate="${ids[0]}"] button`).click();
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    // The other original still fences, and stays selectable here.
    await expect(t.panel().locator(`[data-creation-candidate="${ids[1]}"]`)).toHaveCount(1);
    await t.create().click();
    await expect(t.panel()).toContainText(F2.fenced);
    expect(t.issues()).toHaveLength(1);
    expect(await heldDraft(t)).toEqual(draftB);
    await t.panel().locator(`[data-creation-candidate="${ids[1]}"] button`).click();
    await t.action('Cancel original submission').click();
    await expect(t.panel()).toContainText(M.closed);
    expect(ids.map((id) => t.receipt(id).state)).toEqual(['closed', 'closed']);
    await t.create().click();
    await expect(t.dialog()).toBeHidden();
    expect(t.notes('F2 book B')).toHaveLength(1);
    expect(t.issues()).toHaveLength(2);
    expect(t.receipts().filter((r) => r.state === 'committed')).toHaveLength(1);
    t.evidence('f2-book-two-candidates.json', { ids, receipts: t.receipts(), notes: t.notes('F2 book B') });
  });
});
