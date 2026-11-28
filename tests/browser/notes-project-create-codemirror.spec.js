import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import { createAssetRepository } from '../../src/data/asset-repository.js';
import { closeDatabase, openDatabase, runMigrations } from '../../src/db.js';

// Notes Editor WP04A-3: Project Detail → Related Notes → Create Note on the
// accepted CodeMirror Notes editor, through the built client, the real Project
// host, the shared creation controller and the server's persistence. Exact
// strings throughout: what the browser sent, and the bytes SQLite holds.
// Recovery cases that every creation host shares (lost answer, changed draft,
// Close against a held original, discovery and fencing, delayed recovery
// answers) run on this host in notes-creation-idempotent.spec.js.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04A3_SHOTS
  ? path.resolve(process.env.NOTES_WP04A3_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-3/screens/', import.meta.url));
const EVIDENCE = process.env.NOTES_WP04A3_EVIDENCE
  ? path.resolve(process.env.NOTES_WP04A3_EVIDENCE)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-3/sqlite/', import.meta.url));

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";
const NATIVE_REFUSAL = 'Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.';
const NATIVE_REFUSED_UNRESOLVED = 'This browser cannot send the submission from here, so nothing was sent this time. The earlier submission may still have completed: check its result before submitting again. Your draft is kept here.';
const PANEL_UNCONFIRMED = "We couldn't confirm whether your submission was completed. Your draft is still here.";
const REVIEW_FAILED = 'The created Page could not be opened for review. Your newer changes are still here and have not been saved.';

const FIXTURES = {
  'leading and trailing blank lines': '\n\n\nStarts after blank lines\nEnds\n\n\n',
  'tabs and trailing spaces': '\tIndented\twith tabs   \nTrailing spaces   \n  \t  \n',
  'fenced code indentation': '```js\nfunction f() {\n\tif (x) {\n        return 1;   \n\t}\n}\n```\n',
  'unicode and HTML-like': '# Título — 日本語 🌸\n\nbefore\n\n<br>\nafter <br/> <span class="x">kept</span>\n<!-- note -->\n<script>alert(1)</script>\n',
};
const esc = (value) => JSON.stringify(value);
const hexOf = (value) => Buffer.from(value, 'utf8').toString('hex').toUpperCase();
const CHAPTER = 'Chapter: Lore / First Chapter';
const BOOK = 'Book: Lore (direct Pages)';

// The CodeMirror view of the mounted Create Note dialog.
const VIEW = "document.querySelector('#project-note-create-dialog #content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view";

async function withProject(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04a3-'));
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
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const { projectService, bookService, chapterService, noteService } = app.locals;
    const project = projectService.create({ title: 'Host Project', status: 'tbd' });
    const other = projectService.create({ title: 'Other Project', status: 'tbd' });
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    const alpha = noteService.createNote({ chapterId: chapter.id, title: 'Alpha Page', content: 'Alpha body', projectIds: [project.id] });
    const assets = createAssetRepository(db);
    const art = assets.upsert(project.id, 'art/cover.png', {
      filename: 'cover.png', extension: 'png', mimeType: 'image/png', sizeBytes: 4096, modifiedAt: '2026-08-06 12:00:00',
    });
    assets.upsert(other.id, 'art/elsewhere.png', {
      filename: 'elsewhere.png', extension: 'png', mimeType: 'image/png', sizeBytes: 4096, modifiedAt: '2026-08-06 12:00:00',
    });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const hostPath = `/projects/${project.id}`;
    const createPath = `/notes/projects/${project.id}`;

    const errors = [];
    const consoleErrors = [];
    const requests = [];
    const navigations = [];
    const editorChunks = [];
    let watching = false;
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') consoleErrors.push(message.text()); });
    page.on('request', (request) => {
      const url = new URL(request.url());
      requests.push({
        method: request.method(), path: url.pathname, search: url.search, type: request.resourceType(),
        key: request.headers()['idempotency-key'] || null, body: request.postData() || '',
      });
    });
    const failedResponses = [];
    page.on('response', (response) => {
      if (/\/assets\/notes-editor-codemirror-[^/]+\.js$/.test(new URL(response.url()).pathname)) editorChunks.push(response.status());
      if (response.status() >= 400) failedResponses.push(`${response.status()} ${new URL(response.url()).pathname}`);
    });
    page.on('framenavigated', (frame) => { if (watching && frame === page.mainFrame()) navigations.push(frame.url()); });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });

    const dialog = page.locator('#project-note-create-dialog');
    const toolbar = dialog.getByRole('toolbar', { name: 'Markdown formatting' });
    const form = dialog.locator('#note-form');
    const assetsForm = dialog.locator('#note-assets-form');
    const panel = dialog.locator('[data-creation-recovery]');
    const evaluateView = (fn, arg) => page.evaluate(({ view, source, value }) => {
      // eslint-disable-next-line no-new-func
      const cm = new Function(`return ${view}`)();
      // eslint-disable-next-line no-new-func
      return new Function('cm', 'value', source)(cm, value);
    }, { view: VIEW, source: fn, value: arg });
    const t = {
      app, db, origin, project, other, book, chapter, alpha, art, noteService, requests, navigations, editorChunks, consoleErrors, failedResponses,
      // Console errors other than the fixture Asset's thumbnail (it has no file
      // on disk, so its thumbnail answers 404) and the given extra patterns.
      unexpectedConsole: (extra = null) => {
        const onlyThumbnails = failedResponses.every((entry) => /^404 \/projects\/\d+\/assets\/\d+\/thumbnail$/.test(entry));
        return consoleErrors.filter((text) => !(onlyThumbnails && /status of 404/.test(text)) && !(extra && extra.test(text)));
      },
      dialog, toolbar, form, panel, hostPath, createPath,
      editor: dialog.locator('#content-editor .cm-content'),
      source: dialog.locator('[data-notes-editor-source]'),
      tool: (name) => toolbar.getByRole('button', { name, exact: true }),
      title: dialog.locator('[name="title"]'),
      location: dialog.locator('#note-location-target'),
      locationSummary: dialog.locator('#note-location-dropdown summary'),
      create: dialog.getByRole('button', { name: 'Create', exact: true }),
      close: dialog.getByRole('button', { name: 'Close Create Note' }),
      errorText: dialog.locator('[data-dialog-error-text]'),
      status: dialog.locator('[data-dialog-status]'),
      feedback: page.locator('[data-dialog-feedback]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      editDialog: page.locator('#note-edit-dialog'),
      opener: page.locator('[data-project-related-notes-region] [data-project-related-note-create]'),
      region: page.locator('[data-project-related-notes-region]'),
      action: (name) => panel.getByRole('button', { name, exact: true }),
      assetInput: (id) => assetsForm.locator(`input[value="${id}"]`),
      chooseLocation: async (label) => {
        await t.locationSummary.click();
        await dialog.locator('#note-location-dropdown label', { hasText: label }).click();
        await expect(t.locationSummary).toContainText(label);
      },
      chooseAsset: async () => {
        await expect(dialog.locator('[data-note-assets]')).toBeVisible();
        if (!await assetsForm.evaluate((node) => node.open)) await assetsForm.locator('summary').click();
        await t.assetInput(art.id).check();
        await assetsForm.locator('summary').click();
      },
      markdown: () => form.evaluate((node) => node.__creatorCrateNotesEditor.getMarkdown()),
      paste: (text) => evaluateView(`cm.focus(); cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: value }, selection: { anchor: value.length }, userEvent: 'input.paste' });`, text),
      setCaret: (at) => evaluateView('cm.focus(); cm.dispatch({ selection: { anchor: value }, scrollIntoView: true });', at),
      line: () => evaluateView('return cm.state.doc.lineAt(cm.state.selection.main.head).number;'),
      atEnd: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+End');
        await page.keyboard.insertText(text);
      },
      // Exactly one editor, toolbar, help strip and hidden source textarea, and
      // no Toast UI, preview or second editor anywhere on the page.
      single: async () => {
        await expect(dialog.locator('.cm-editor')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-toolbar')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-help')).toHaveCount(1);
        await expect(t.source).toBeHidden();
        await expect(page.locator('.toastui-editor-defaultUI, .toastui-editor-md-preview, .toastui-editor-mode-switch')).toHaveCount(0);
        expect(await page.locator('.cm-editor').count()).toBe(1);
      },
      clean: async (label) => {
        await expect(t.title, label).toHaveValue('');
        expect(await t.markdown(), label).toBe('');
        await expect(t.location, label).toHaveValue('');
        await expect(t.tool('Undo'), label).toBeDisabled();
        await expect(t.tool('Redo'), label).toBeDisabled();
        await expect(dialog.locator('[data-dialog-error]'), label).toBeHidden();
        await expect(panel, label).toBeHidden();
      },
      guarded: async () => {
        await t.close.click();
        const asked = await t.confirmation.isVisible();
        if (asked) await t.confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
        return asked;
      },
      creates: () => requests.filter((r) => r.method === 'POST' && r.path === createPath),
      issues: () => requests.filter((r) => r.method === 'POST' && r.path === '/creation-operations'),
      toastRequests: () => requests.filter((r) => /\/assets\/(esm-[^/]+\.js|toastui-editor[^/]*\.css)$/.test(r.path)),
      lastBody: () => {
        const body = new URLSearchParams(t.creates().at(-1).body);
        return {
          has: body.has('content'), content: body.get('content'), title: body.get('title'), targetContainer: body.get('targetContainer'),
          assetIds: body.getAll('assetIds[]').filter(Boolean),
        };
      },
      notes: (title) => db.prepare('SELECT * FROM notes WHERE title = ? ORDER BY id').all(title),
      noteCount: () => db.prepare('SELECT COUNT(*) AS n FROM notes').get().n,
      contentHex: (id) => db.prepare('SELECT hex(CAST(content AS BLOB)) AS hex FROM notes WHERE id = ?').get(id).hex,
      projectLinks: (id) => db.prepare('SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id').all(id).map((r) => r.project_id),
      assetLinks: (id) => db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id').all(id).map((r) => r.asset_id),
      bookPages: () => db.prepare("SELECT item_id FROM book_contents WHERE book_id = ? AND item_type = 'page' ORDER BY sort_order").all(book.id).map((r) => r.item_id),
      identity: (id) => db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?').get(id)?.operation_id ?? null,
      receipts: () => db.prepare('SELECT operation_id, operation_type, target_scope, state FROM creation_operations ORDER BY issued_at, operation_id').all(),
      revisions: (id) => db.prepare('SELECT COUNT(*) AS n FROM note_revisions WHERE note_id = ?').get(id).n,
      visit: async () => {
        watching = false;
        await page.goto(origin + hostPath);
        await expect(page.locator('[data-project-related-note-editor][data-project-related-note-editor-bound="true"]')).toBeAttached();
        navigations.length = 0;
        watching = true;
        await page.evaluate(() => { window.__hostDocument = true; });
      },
      kept: async () => {
        expect(navigations).toEqual([]);
        expect(await page.evaluate(() => window.__hostDocument === true)).toBe(true);
        expect(new URL(page.url()).pathname).toBe(hostPath);
      },
      open: async () => {
        await t.opener.click();
        await expect(dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
      },
      dropFetch: () => page.evaluate(() => { window.__fetch = window.fetch; window.fetch = undefined; }),
      restoreFetch: () => page.evaluate(() => { window.fetch = window.__fetch; }),
      shot: async (name, target = page) => {
        fs.mkdirSync(SHOTS, { recursive: true });
        await target.screenshot({ path: path.join(SHOTS, name) });
      },
      evidence: (name, value) => {
        fs.mkdirSync(EVIDENCE, { recursive: true });
        fs.writeFileSync(path.join(EVIDENCE, name), `${JSON.stringify(value, null, 2)}\n`);
      },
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

// ── A: first open ──
test('A: Create Note mounts exactly one CodeMirror editor with its toolbar and help, no Toast UI and no preview; placement and Connections as before', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open();
    await t.single();
    expect(await t.form.getAttribute('data-notes-editor-engine')).toBe('codemirror');
    expect(await t.form.getAttribute('data-notes-editor-new-content')).toBe('');
    expect(await t.form.getAttribute('data-creation-operation')).toBe('notes.project-note.create');
    expect(await t.form.getAttribute('data-creation-scope')).toBe(`project:${t.project.id}`);
    expect(await t.form.evaluate((node) => ({
      preservesSource: node.__creatorCrateNotesEditor.preservesSource,
      createsContent: node.__creatorCrateNotesEditor.createsContent,
      refuses: node.__creatorCrateNotesEditor.refusesNativeSubmission,
    }))).toEqual({ preservesSource: true, createsContent: true, refuses: true });
    expect(t.editorChunks).toEqual([200]);
    expect(t.toastRequests()).toEqual([]);
    // One full-width source: no preview, rendered pane or mode switch.
    expect(await t.dialog.locator('[contenteditable="true"]').count()).toBe(1);
    const widths = await t.dialog.evaluate((node) => {
      const host = node.querySelector('#content-editor').getBoundingClientRect();
      const field = node.querySelector('[data-dialog-field="content"]').getBoundingClientRect();
      return { host: Math.round(host.width), field: Math.round(field.width) };
    });
    expect(widths.host).toBeGreaterThanOrEqual(widths.field - 2);
    for (const name of ['Heading', 'Bold', 'Italic', 'Strikethrough', 'Quote', 'Bullet list', 'Numbered list', 'Task list', 'Link',
      'Inline code', 'Code block', 'Horizontal rule', 'Insert table', 'Edit table', 'Go to heading', 'Go to line', 'Find and replace', 'Undo', 'Redo']) {
      await expect(t.tool(name), name).toHaveCount(1);
    }
    await expect(t.dialog.getByRole('button', { name: 'Markdown help' })).toHaveCount(1);
    // Placement and Connections, unchanged.
    await expect(t.dialog.locator('#notes-editor-heading')).toHaveText('Note contents');
    await expect(t.locationSummary).toContainText('Choose a Book or Chapter');
    expect(await t.location.evaluate((select) => [...select.options].map((option) => option.value)))
      .toEqual(['', `book:${t.book.id}`, `chapter:${t.chapter.id}`]);
    await expect(t.dialog.locator(`#note-projects-form input[value="${t.project.id}"]`)).toBeChecked();
    await expect(t.dialog.locator(`#note-projects-form input[value="${t.project.id}"]`)).toBeDisabled();
    await expect(t.dialog.locator('#note-assets-form input[type="checkbox"]')).toHaveCount(1);
    // Initial focus as every app dialog places it (app-dialogs.js: an
    // [autofocus] control, else the Close control), inside the modal dialog.
    expect(await t.dialog.evaluate((node) => node.matches(':modal') && node.contains(document.activeElement))).toBe(true);
    await expect(t.close).toBeFocused();
    await t.clean('first open');
    expect(await t.guarded()).toBe(false);
    await expect(t.dialog).toBeHidden();
    await expect(t.opener).toBeFocused();
    await t.shot('a-closed-host.png');
    await t.open();
    await t.single();
    await t.shot('a-first-open.png', t.dialog);
    expect(t.toastRequests()).toEqual([]);
    expect(t.creates()).toHaveLength(0);
    expect(t.unexpectedConsole()).toEqual([]);
  });
});

// ── B, D: normal keyed creation with exact source, placement and Connections ──
test('B/D: Chapter and Book-root Notes are created once each under a key, with exact source bytes, the Project Asset and a Related Notes refresh', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProject(page, async (t) => {
    await t.visit();
    const cases = [
      { title: 'Chapter Exact', location: CHAPTER, asset: true, source: '\n\t# Chapter source  \n\n```sh\n    echo "ok"\n```\n<b>kept</b> — ✓ 日本語\n\n' },
      { title: 'Book Exact', location: BOOK, asset: false, source: 'Book root, LF only\n\ttab  \n' },
    ];
    const evidence = [];
    for (const item of cases) {
      await t.open();
      await t.title.fill(item.title);
      await t.paste(item.source);
      await t.atEnd('typed');
      const expected = `${item.source}typed`;
      expect(esc(await t.markdown())).toBe(esc(expected));
      await t.chooseLocation(item.location);
      if (item.asset) await t.chooseAsset();
      if (item.asset) await t.shot('b-chapter-draft.png', t.dialog);
      await t.create.click();
      await expect(t.dialog).toBeHidden();
      await expect(t.feedback).toContainText(`Note “${item.title}” created.`);
      const [note] = t.notes(item.title);
      await expect(t.feedback.locator('[data-page-view]')).toHaveAttribute('href', `/notes/${note.id}`);
      await expect(t.feedback.locator('[data-page-view]')).toHaveText('View Note');
      await t.kept();
      const post = t.creates().at(-1);
      expect(post.key).toMatch(/^cco1\./);
      const body = t.lastBody();
      expect(body.has).toBe(true);
      expect(esc(body.content)).toBe(esc(expected));
      expect(body.targetContainer).toBe(item.location === CHAPTER ? `chapter:${t.chapter.id}` : `book:${t.book.id}`);
      expect(body.assetIds).toEqual(item.asset ? [String(t.art.id)] : []);
      expect(t.notes(item.title)).toHaveLength(1);
      expect(esc(note.content)).toBe(esc(expected));
      expect(t.contentHex(note.id)).toBe(hexOf(expected));
      expect(note.book_id).toBe(t.book.id);
      expect(note.chapter_id).toBe(item.location === CHAPTER ? t.chapter.id : null);
      expect(t.projectLinks(note.id)).toEqual([t.project.id]);
      expect(t.assetLinks(note.id)).toEqual(item.asset ? [t.art.id] : []);
      expect(t.identity(note.id)).toBeTruthy();
      // Related Notes shows it in place.
      await expect(t.region.locator(`[data-project-related-note="${note.id}"]`)).toHaveCount(1);
      evidence.push({ title: item.title, id: note.id, hex: t.contentHex(note.id), expectedHex: hexOf(expected), chapterId: note.chapter_id, bookId: note.book_id, projects: t.projectLinks(note.id), assets: t.assetLinks(note.id), operation: t.identity(note.id) });
    }
    expect(t.bookPages()).toContain(t.notes('Book Exact')[0].id);
    expect(t.creates()).toHaveLength(2);
    expect(t.issues()).toHaveLength(2);
    expect(new Set(t.creates().map((r) => r.key)).size).toBe(2);
    expect(t.receipts().map((r) => [r.operation_type, r.target_scope, r.state])).toEqual([
      ['notes.project-note.create', `project:${t.project.id}`, 'committed'],
      ['notes.project-note.create', `project:${t.project.id}`, 'committed'],
    ]);
    await t.shot('b-related-notes-refreshed.png');
    // A fresh session after creation: nothing carried over.
    await t.open();
    await t.single();
    await t.clean('after create');
    await expect(t.assetInput(t.art.id)).not.toBeChecked();
    expect(await t.guarded()).toBe(false);
    t.evidence('b-created-notes.json', evidence);
    expect(t.toastRequests()).toEqual([]);
  });
});

// ── C, D: empty content and the exact fixtures ──
test('C/D: explicit and erased empty bodies and every exact fixture are stored as sent, byte for byte', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const evidence = {};
    // An explicit empty body after a discarded stale draft.
    await t.open();
    await t.title.fill('Stale');
    await t.atEnd('stale draft words');
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(t.dialog).toBeHidden();
    await t.open();
    await t.clean('after discard');
    await t.title.fill('Empty Note');
    await t.chooseLocation(CHAPTER);
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    expect(t.lastBody()).toMatchObject({ has: true, content: '' });
    const [empty] = t.notes('Empty Note');
    expect(t.contentHex(empty.id)).toBe('');
    // Typed, then erased.
    await t.open();
    await t.title.fill('Erased Note');
    await t.atEnd('to be removed');
    await page.keyboard.press('Control+A');
    await page.keyboard.press('Delete');
    expect(await t.markdown()).toBe('');
    await t.chooseLocation(BOOK);
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    expect(t.lastBody()).toMatchObject({ has: true, content: '' });
    expect(t.contentHex(t.notes('Erased Note')[0].id)).toBe('');
    evidence.empty = { explicit: t.contentHex(empty.id), erased: t.contentHex(t.notes('Erased Note')[0].id) };

    let index = 0;
    for (const [name, source] of Object.entries(FIXTURES)) {
      await test.step(name, async () => {
        await t.open();
        await t.title.fill(name);
        await t.paste(source);
        expect(esc(await t.markdown())).toBe(esc(source));
        await t.chooseLocation(index % 2 ? BOOK : CHAPTER);
        index += 1;
        await t.create.click();
        await expect(t.dialog).toBeHidden();
        expect(esc(t.lastBody().content)).toBe(esc(source));
        const [note] = t.notes(name);
        expect(esc(note.content)).toBe(esc(source));
        expect(t.contentHex(note.id)).toBe(hexOf(source));
        evidence[name] = { hex: t.contentHex(note.id), expected: hexOf(source) };
      });
    }
    expect(t.notes('Stale')).toHaveLength(0);
    expect(t.creates()).toHaveLength(Object.keys(FIXTURES).length + 2);
    expect(t.creates().every((r) => /^cco1\./.test(r.key))).toBe(true);
    t.evidence('cd-exact-bytes.json', evidence);
  });
});

// ── E: validation ──
test('E: missing title, missing location and a server refusal keep the draft, location, Connections and history; corrected submissions create once', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open();
    const source = 'Kept\tbody  \n';
    await t.paste(source);
    await t.chooseAsset();
    // Missing title, location chosen.
    await t.chooseLocation(CHAPTER);
    await t.create.click();
    await expect(t.dialog.locator('#note-create-title-error')).toHaveText('Title is required.');
    await expect(t.title).toBeFocused();
    expect(t.noteCount()).toBe(1);
    expect(esc(await t.markdown())).toBe(esc(source));
    await expect(t.location).toHaveValue(`chapter:${t.chapter.id}`);
    await expect(t.assetInput(t.art.id)).toBeChecked();
    await expect(t.tool('Undo')).toBeEnabled();
    await t.single();
    await t.shot('e-missing-title.png', t.dialog);

    // Missing location (cleared through the native select the dropdown mirrors).
    await t.title.fill('Validated Note');
    await t.location.evaluate((select) => { select.value = ''; select.dispatchEvent(new Event('change', { bubbles: true })); });
    await t.create.click();
    await expect(t.dialog.locator('#targetContainer-error, [data-dialog-field="targetContainer"] .field-error-message')).toContainText('Choose a Book or Chapter');
    expect(t.noteCount()).toBe(1);
    expect(esc(await t.markdown())).toBe(esc(source));
    await expect(t.title).toHaveValue('Validated Note');
    await expect(t.tool('Undo')).toBeEnabled();
    await t.shot('e-missing-location.png', t.dialog);

    // A server refusal: the chosen Chapter is deleted after it was chosen.
    const doomed = t.app.locals.chapterService.createChapter({ bookId: t.book.id, title: 'Doomed Chapter' });
    await t.dialog.locator('#note-form').evaluate((node, id) => {
      const select = node.querySelector('#note-location-target');
      const option = document.createElement('option');
      option.value = `chapter:${id}`;
      option.textContent = 'Chapter: Lore / Doomed Chapter';
      select.append(option);
      select.value = option.value;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    }, doomed.id);
    t.db.prepare('DELETE FROM chapters WHERE id = ?').run(doomed.id);
    await t.create.click();
    await expect(t.dialog).toBeVisible();
    await expect(t.dialog.locator('[data-dialog-error], [data-creation-recovery]').first()).toBeVisible();
    await expect(t.dialog).toContainText('Chapter is no longer available');
    expect(t.noteCount()).toBe(1);
    expect(esc(await t.markdown())).toBe(esc(source));
    await expect(t.assetInput(t.art.id)).toBeChecked();
    await expect(t.tool('Undo')).toBeEnabled();
    await t.shot('e-server-refusal.png', t.dialog);

    // Corrected: a real location. One Note, the exact source.
    await t.chooseLocation(BOOK);
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    const created = t.notes('Validated Note');
    expect(created).toHaveLength(1);
    expect(t.contentHex(created[0].id)).toBe(hexOf(source));
    expect(created[0].chapter_id).toBeNull();
    expect(t.assetLinks(created[0].id)).toEqual([t.art.id]);
    await t.kept();
    t.evidence('e-validation.json', { receipts: t.receipts(), creates: t.creates().map((r) => ({ key: r.key?.slice(0, 5) })) });
  });
});

// ── F: dirty lifecycle ──
test('F: Close and Escape ask about a dirty draft; Keep editing keeps it; Discard resets; reopen and successful creation start clean', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open();
    await t.title.fill('Dirty');
    await t.atEnd('dirty words');
    await t.chooseLocation(CHAPTER);
    await t.chooseAsset();
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe('');
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe('dirty words');
    for (const dismiss of [() => t.close.click(), () => page.keyboard.press('Escape')]) {
      await t.title.focus();
      await dismiss();
      await expect(t.confirmation).toBeVisible();
      await t.confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
      await expect(t.dialog).toBeVisible();
      await expect(t.title).toHaveValue('Dirty');
      expect(await t.markdown()).toBe('dirty words');
      await expect(t.location).toHaveValue(`chapter:${t.chapter.id}`);
      await expect(t.assetInput(t.art.id)).toBeChecked();
      await expect(t.tool('Undo')).toBeEnabled();
    }
    // The body alone is a dirty draft too.
    await t.title.fill('');
    await t.location.evaluate((select) => { select.value = ''; select.dispatchEvent(new Event('change', { bubbles: true })); });
    await t.assetInput(t.art.id).evaluate((input) => { input.checked = false; input.dispatchEvent(new Event('change', { bubbles: true })); });
    expect(await t.guarded()).toBe(true);
    await t.shot('f-dirty-confirmation.png');
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(t.dialog).toBeHidden();
    await expect(t.opener).toBeFocused();
    for (let round = 1; round <= 2; round += 1) {
      await t.open();
      await t.single();
      await t.clean(`reopen ${round}`);
      await expect(t.assetInput(t.art.id)).not.toBeChecked();
      await page.keyboard.press('Escape');
      await expect(t.dialog).toBeHidden();
      await expect(t.confirmation).toBeHidden();
    }
    await t.open();
    await t.title.fill('Lifecycle');
    await t.atEnd('lifecycle body');
    await t.chooseLocation(CHAPTER);
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.feedback).toContainText('Note “Lifecycle” created.');
    await t.open();
    await t.single();
    await t.clean('after create');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.creates()).toHaveLength(1);
    await t.kept();
  });
});

// ── G: pending issuance and delivery ──
const PANEL_CREATED_CHANGED = 'The original submission was created. Your newer changes are still here and have not been saved.';
test('G: Create captures the exact source before issuance; the frozen editor takes no typing; repeated activation sends nothing more; a late change never replaces the original', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open();
    const source = 'Captured\tsource  \n\nline two\n';
    await t.title.fill('Pending Note');
    await t.paste(source);
    await t.chooseLocation(CHAPTER);
    // Hold the ticket issuance.
    let releaseIssue;
    const issueHeld = new Promise((resolve) => { releaseIssue = resolve; });
    await page.route((url) => url.pathname === '/creation-operations', async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await issueHeld;
      return route.fallback();
    }, { times: 1 });
    await t.create.click();
    await expect.poll(() => t.issues().length).toBe(1);
    await expect(t.dialog).toHaveAttribute('data-dialog-state', 'pending');
    // The form is frozen (inert): the user's typing reaches neither the
    // editor nor the title, and nothing dismisses or resubmits it.
    await t.editor.click({ force: true, timeout: 2000 }).catch(() => {});
    await page.keyboard.type('typed while issuing');
    expect(esc(await t.markdown())).toBe(esc(source));
    await expect(t.title).toHaveValue('Pending Note');
    await t.create.click({ force: true, timeout: 2000 }).catch(() => {});
    await page.keyboard.press('Control+Enter');
    await page.keyboard.press('Escape');
    await t.close.click({ force: true, timeout: 2000 }).catch(() => {});
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await t.shot('g-pending-issuance.png', t.dialog);
    // A change made beneath the freeze (programmatically, after capture) is
    // a newer draft: it never replaces the captured original.
    await t.paste('CHANGED AFTER CAPTURE');
    // Hold the delivery too.
    let releasePost;
    const postHeld = new Promise((resolve) => { releasePost = resolve; });
    await page.route((url) => url.pathname === t.createPath, async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await postHeld;
      return route.fallback();
    }, { times: 1 });
    releaseIssue();
    await expect.poll(() => t.creates().length).toBe(1);
    await expect(t.status).toHaveText('Creating Note…');
    await t.create.click({ force: true, timeout: 2000 }).catch(() => {});
    await page.keyboard.press('Escape');
    await t.dialog.locator('#note-form').evaluate((node) => node.requestSubmit());
    await expect(t.dialog).toBeVisible();
    releasePost();
    await expect(t.panel).toContainText(PANEL_CREATED_CHANGED);
    expect(t.issues()).toHaveLength(1);
    expect(t.creates()).toHaveLength(1);
    expect(esc(t.lastBody().content)).toBe(esc(source));
    const [note] = t.notes('Pending Note');
    expect(t.contentHex(note.id)).toBe(hexOf(source));
    expect(t.noteCount()).toBe(2);
    expect(await t.markdown()).toBe('CHANGED AFTER CAPTURE');
    const statusAfter = await t.status.textContent();
    await t.shot('g-created-newer-retained.png', t.dialog);
    // Discarding the newer change completes the original only.
    await t.action('Discard newer changes').click();
    await expect(t.panel).toBeHidden();
    expect(t.noteCount()).toBe(2);
    expect(t.creates()).toHaveLength(1);
    expect(t.contentHex(note.id)).toBe(hexOf(source));
    t.evidence('g-pending.json', {
      issues: t.issues().length, creates: t.creates().length, hex: t.contentHex(note.id), expected: hexOf(source), statusAfterCreatedChanged: statusAfter,
    });
  });
});

// ── M: native submission refusal ──
test('M: native submission is refused after, while and without its editor, without fetch and while an original is unresolved; nothing unsafe is sent', async ({ page }) => {
  await withProject(page, async (t) => {
    // After initialization, nothing outstanding.
    await t.visit();
    await t.open();
    await t.title.fill('Native After');
    await t.paste('native\tdraft  \n\nline');
    await t.chooseLocation(CHAPTER);
    await t.dropFetch();
    await t.create.click();
    await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
    await page.waitForTimeout(300);
    expect(t.creates()).toHaveLength(0);
    expect(t.issues()).toHaveLength(0);
    await t.kept();
    await t.single();
    expect(esc(await t.markdown())).toBe(esc('native\tdraft  \n\nline'));
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe('');
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe('native\tdraft  \n\nline');
    await t.shot('m-refused-after-init.png', t.dialog);
    await t.restoreFetch();
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    expect(t.contentHex(t.notes('Native After')[0].id)).toBe(hexOf('native\tdraft  \n\nline'));

    // While the engine is still loading (and so before it initialized).
    let release;
    let startedResolve;
    const started = new Promise((resolve) => { startedResolve = resolve; });
    const hold = new Promise((resolve) => { release = resolve; });
    await page.route('**/assets/notes-editor-codemirror-*.js', async (route) => {
      startedResolve();
      await hold;
      return route.continue();
    });
    await t.visit();
    await t.opener.click();
    await expect(t.dialog).toBeVisible();
    await started;
    await expect(t.source).toBeVisible();
    await expect(t.dialog.locator('.cm-editor')).toHaveCount(0);
    expect(await t.form.evaluate((node) => node.__creatorCrateNotesEditor.refusesNativeSubmission)).toBe(true);
    await t.title.fill('Native Loading');
    await t.source.fill('typed while\nloading\t');
    await t.chooseLocation(BOOK);
    await t.dropFetch();
    await t.create.click();
    await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
    await page.waitForTimeout(300);
    expect(t.creates()).toHaveLength(1);
    await t.kept();
    release();
    await expect(t.editor).toBeVisible();
    await t.single();
    expect(esc(await t.markdown())).toBe(esc('typed while\nloading\t'));
    await t.restoreFetch();
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    expect(t.contentHex(t.notes('Native Loading')[0].id)).toBe(hexOf('typed while\nloading\t'));
    await page.unroute('**/assets/notes-editor-codemirror-*.js');

    // A failed engine load: the textarea stays, still refused without fetch.
    await page.route('**/assets/notes-editor-codemirror-*.js', (route) => route.abort());
    await t.visit();
    await t.opener.click();
    await expect(t.dialog).toBeVisible();
    await expect(t.source).toBeVisible();
    await t.title.fill('Native Fallback');
    await t.source.fill('fallback\tsource  \n');
    await t.chooseLocation(CHAPTER);
    await t.dropFetch();
    await t.create.click();
    await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
    await page.waitForTimeout(300);
    expect(t.creates()).toHaveLength(2);
    await t.kept();
    await t.shot('m-refused-failed-load.png', t.dialog);
    await t.restoreFetch();
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    expect(t.contentHex(t.notes('Native Fallback')[0].id)).toBe(hexOf('fallback\tsource  \n'));
    await page.unroute('**/assets/notes-editor-codemirror-*.js');

    // An unresolved original keeps its own, more specific warning.
    await t.visit();
    await t.open();
    await t.title.fill('Native Unresolved');
    await t.paste('unresolved\n');
    await t.chooseLocation(CHAPTER);
    await page.route((url) => url.pathname === t.createPath, async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await route.fetch();
      return route.abort('connectionreset');
    }, { times: 1 });
    await t.create.click();
    await expect(t.panel).toContainText(PANEL_UNCONFIRMED);
    const creates = t.creates().length;
    await t.dropFetch();
    await t.create.click();
    await expect(t.errorText).toHaveText(NATIVE_REFUSED_UNRESOLVED);
    await page.waitForTimeout(300);
    expect(t.creates()).toHaveLength(creates);
    await t.kept();
    await t.restoreFetch();
    await t.action('Check result').click();
    await expect(t.dialog).toBeHidden();
    expect(t.notes('Native Unresolved')).toHaveLength(1);
    expect(t.creates().filter((r) => r.key === null)).toEqual([]);
    expect(t.creates()).toHaveLength(creates);
    expect(t.unexpectedConsole(/notes-editor-codemirror|ERR_FAILED|Failed to fetch dynamically imported module|ERR_CONNECTION_RESET|net::/)).toEqual([]);
  });
});

// ── J (+I): the Review changes handoff with CodeMirror on both sides ──
test('J: a failed Review changes handoff restores the same CodeMirror editor with draft B and its history; the successful one releases it exactly once', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProject(page, async (t) => {
    await t.visit();
    await t.open();
    const original = { title: 'Original A', body: 'Exact original A\n' };
    await t.title.fill(original.title);
    await t.paste(original.body);
    await t.chooseLocation(CHAPTER);
    await page.route((url) => url.pathname === t.createPath, async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await route.fetch();
      return route.abort('connectionreset');
    }, { times: 1 });
    await t.create.click();
    await expect(t.panel).toContainText(PANEL_UNCONFIRMED);
    const [created] = t.notes(original.title);
    expect(t.contentHex(created.id)).toBe(hexOf(original.body));
    // Newer draft B: title, exact body, Asset, and another location.
    const draft = { title: 'Draft B', body: 'Exact newer draft B\n\tkept  \n' };
    await t.title.fill(draft.title);
    await t.paste(draft.body);
    await t.chooseAsset();
    await t.chooseLocation(BOOK);
    await t.action('Check result').click();
    await expect(t.action('Review changes')).toBeVisible();
    // Watch the source editor's controller: who releases it, and how often.
    await t.form.evaluate((node) => {
      window.__sourceForm = node;
      window.__sourceReleases = 0;
      const ctrl = node.__creatorCrateNotesEditor;
      const destroy = ctrl.destroy;
      ctrl.destroy = function counted() { window.__sourceReleases += 1; return destroy.call(this); };
    });
    const sourceView = () => page.evaluate(() => window.__sourceForm.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view === window.__sourceView);
    await page.evaluate((view) => {
      // eslint-disable-next-line no-new-func
      window.__sourceView = new Function(`return ${view}`)();
    }, VIEW);

    const expectKept = async (label) => {
      await expect(t.dialog, label).toBeVisible();
      await expect(t.editDialog, label).toHaveCount(0);
      await expect(t.status, label).toHaveText(REVIEW_FAILED);
      await expect(t.action('Review changes'), label).toBeVisible();
      await expect(t.title, label).toHaveValue(draft.title);
      expect(esc(await t.markdown()), label).toBe(esc(draft.body));
      await expect(t.location, label).toHaveValue(`book:${t.book.id}`);
      await expect(t.assetInput(t.art.id), label).toBeChecked();
      expect(await sourceView(), label).toBe(true);
      expect(await page.evaluate(() => window.__sourceReleases), label).toBe(0);
      await expect(page.locator('.cm-editor'), label).toHaveCount(1);
      // Its history survived: Undo and Redo work on the restored editor, and it
      // still takes typing.
      await t.tool('Undo').click();
      await expect.poll(t.markdown, label).not.toBe(draft.body);
      await t.tool('Redo').click();
      await expect.poll(t.markdown, label).toBe(draft.body);
      await t.atEnd('x');
      await expect.poll(t.markdown, label).toBe(`${draft.body}x`);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown, label).toBe(draft.body);
      expect(t.notes(original.title), label).toHaveLength(1);
      expect(t.notes(draft.title), label).toHaveLength(0);
      expect(t.revisions(created.id), label).toBe(0);
      expect(t.noteCount(), label).toBe(2);
      expect(t.creates(), label).toHaveLength(1);
      expect(t.requests.filter((r) => r.method === 'POST' && r.path === `/notes/${created.id}`), label).toHaveLength(0);
    };

    // The receiving mounter refuses.
    await page.evaluate(() => {
      const ctrl = document.querySelector('[data-project-related-note-editor]').__creatorCrateProjectRelatedNoteEditor;
      ctrl.__beginReview = ctrl.beginReview;
      ctrl.beginReview = () => null;
    });
    await t.action('Review changes').click();
    await expectKept('mounter refused');
    await page.evaluate(() => {
      const ctrl = document.querySelector('[data-project-related-note-editor]').__creatorCrateProjectRelatedNoteEditor;
      ctrl.beginReview = ctrl.__beginReview;
    });
    // The receiving Edit Page dialog opens but cannot acquire the draft (its
    // source is missing): it is given up and the Create Note put back.
    await page.route((url) => url.pathname === `/notes/${created.id}`, async (route) => {
      if (route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
      const response = await route.fetch();
      const html = (await response.text()).replace('data-notes-editor-source', 'data-notes-editor-source-missing');
      return route.fulfill({ response, body: html });
    }, { times: 1 });
    await t.action('Review changes').click();
    await expectKept('not acquired');
    await t.shot('j-handoff-failed-restored.png', t.dialog);
    // No obsolete initialization recreated anything for the given-up dialog.
    await page.waitForTimeout(1300);
    await expect(page.locator('.cm-editor')).toHaveCount(1);
    expect(await page.evaluate(() => window.__sourceReleases)).toBe(0);

    // The successful handoff.
    await t.action('Review changes').click();
    await expect(t.editDialog).toBeVisible();
    await expect(page.locator('#project-note-create-dialog')).toHaveCount(0);
    await expect(t.editDialog.locator('[name="title"]')).toHaveValue(draft.title);
    const editForm = t.editDialog.locator('[data-notes-editor-form]');
    expect(esc(await editForm.evaluate((node) => node.__creatorCrateNotesEditor.getMarkdown()))).toBe(esc(draft.body));
    await expect(t.editDialog.locator(`#note-assets-form input[value="${t.art.id}"]`)).toBeChecked();
    await expect(t.editDialog.locator('#note-move-target')).toHaveValue(`book:${t.book.id}`);
    await expect(t.editDialog.locator('[data-note-creation-review-placement]')).toContainText('Saving does not move the Page');
    await expect(t.editDialog.locator('.cm-editor')).toHaveCount(1);
    await t.shot('j-review-edit-dialog.png', t.editDialog);
    // Released exactly once, after the release delay; one live editor remains.
    await page.waitForTimeout(1300);
    expect(await page.evaluate(() => window.__sourceReleases)).toBe(1);
    expect(await page.evaluate(() => window.__sourceForm.__creatorCrateNotesEditor.destroyed())).toBe(true);
    expect(await page.evaluate(() => window.__sourceForm.isConnected)).toBe(false);
    await expect(page.locator('.cm-editor')).toHaveCount(1);
    // Nothing was saved yet; the explicit Save updates the created Note.
    expect(t.revisions(created.id)).toBe(0);
    expect(t.contentHex(created.id)).toBe(hexOf(original.body));
    await t.editDialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(t.editDialog).toBeHidden();
    const [saved] = t.notes(draft.title);
    expect(saved.id).toBe(created.id);
    expect(t.contentHex(saved.id)).toBe(hexOf(draft.body));
    expect(saved.chapter_id).toBe(t.chapter.id);
    expect(t.assetLinks(saved.id)).toEqual([t.art.id]);
    expect(t.revisions(saved.id)).toBe(1);
    expect(t.noteCount()).toBe(2);
    expect(t.creates()).toHaveLength(1);
    expect(t.issues()).toHaveLength(1);
    expect(await page.evaluate(() => window.__sourceReleases)).toBe(1);
    t.evidence('j-review-handoff.json', { created: created.id, savedHex: t.contentHex(saved.id), expected: hexOf(draft.body), revisions: t.revisions(saved.id), receipts: t.receipts() });
  });
});

// ── N: host replacement during delayed initialization ──
test('N: a Create Note replaced while its editor loads never initializes; the current one does, and a superseded load mounts nothing', async ({ page }) => {
  await withProject(page, async (t) => {
    let release;
    let startedResolve;
    const started = new Promise((resolve) => { startedResolve = resolve; });
    const hold = new Promise((resolve) => { release = resolve; });
    await page.route('**/assets/notes-editor-codemirror-*.js', async (route) => {
      startedResolve();
      await hold;
      return route.continue();
    });
    await t.visit();
    await t.opener.click();
    await expect(t.dialog).toBeVisible();
    await started;
    await t.form.evaluate((node) => {
      window.__obsolete = node;
      window.__obsoleteAttach = 0;
      const ctrl = node.__creatorCrateNotesEditor;
      const attach = ctrl.attach;
      ctrl.attach = function counted(next) { window.__obsoleteAttach += 1; return attach.call(this, next); };
    });
    // Closed clean while loading; the next Create reads afresh and replaces it.
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.opener.click();
    await expect(t.dialog).toBeVisible();
    expect(await page.evaluate(() => window.__obsolete.isConnected)).toBe(false);
    await t.title.fill('Current Note');
    await t.source.fill('current\tdraft\n');
    release();
    await expect(t.editor).toBeVisible();
    await t.single();
    expect(esc(await t.markdown())).toBe(esc('current\tdraft\n'));
    await page.waitForTimeout(1300);
    expect(await page.evaluate(() => ({
      attach: window.__obsoleteAttach,
      shadow: Boolean(window.__obsolete.querySelector('[data-notes-editor-host]').shadowRoot),
      bound: window.__obsolete.dataset.notesEditorBound ?? null,
    }))).toEqual({ attach: 0, shadow: false, bound: null });
    await expect(page.locator('.cm-editor')).toHaveCount(1);
    await page.unroute('**/assets/notes-editor-codemirror-*.js');

    // A Create load superseded by Edit mounts nothing; Edit gets the one editor.
    let releaseRead;
    const readHeld = new Promise((resolve) => { releaseRead = resolve; });
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(t.dialog).toBeHidden();
    // The superseded read is aborted by the page; its held route then has nothing to continue.
    await page.route((url) => url.pathname === `${t.createPath}/new`, async (route) => {
      await readHeld;
      return route.fallback().catch(() => {});
    }, { times: 1 });
    await t.opener.click();
    await expect.poll(() => t.requests.filter((r) => r.path === `${t.createPath}/new`).length).toBe(3);
    await page.locator(`[data-project-related-note-edit="${t.alpha.id}"]`).click();
    await expect(t.editDialog).toBeVisible();
    releaseRead();
    await page.waitForTimeout(500);
    await expect(page.locator('#project-note-create-dialog')).toHaveCount(0);
    await expect(t.editDialog.locator('.cm-editor')).toHaveCount(1);
    await expect(page.locator('.cm-editor')).toHaveCount(1);
    await t.editDialog.getByRole('button', { name: 'Close Edit Page' }).click();
    await expect(t.editDialog).toBeHidden();
    // Create works afterwards.
    await t.open();
    await t.single();
    await t.clean('after supersession');
    expect(t.creates()).toHaveLength(0);
    await t.kept();
  });
});

// ── Responsive and accessibility ──
const frames = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const caretVisible = (page) => page.evaluate(() => {
  const host = document.querySelector('#project-note-create-dialog #content-editor');
  const caret = [...host.shadowRoot.querySelectorAll('.cm-cursorLayer .cm-cursor')]
    .map((node) => node.getBoundingClientRect()).find((rect) => rect.bottom > rect.top);
  if (!caret) return false;
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  let clip = { top: 0, left: 0, bottom: innerHeight, right: innerWidth };
  for (let node = view.scrollDOM; node;) {
    if (node.nodeType === 1 && (node === view.scrollDOM || getComputedStyle(node).overflowY !== 'visible')) {
      const rect = node.getBoundingClientRect();
      clip = { top: Math.max(clip.top, rect.top), bottom: Math.min(clip.bottom, rect.bottom), left: Math.max(clip.left, rect.left), right: Math.min(clip.right, rect.right) };
    }
    node = node.parentNode instanceof ShadowRoot ? node.parentNode.host : node.parentElement;
  }
  return caret.top >= clip.top - 0.5 && caret.bottom <= clip.bottom + 0.5 && caret.left >= clip.left - 0.5 && caret.right <= clip.right + 0.5;
});
const WRAPPED_SOURCE = Array.from({ length: 50 }, (_, i) => `Editing line ${i + 1}: ${'a short phrase with wrapped words '.repeat(4)}`).join('\n');
const VIEWPORTS = [
  { name: '1280x900', width: 1280, height: 900 },
  { name: '390x800', width: 390, height: 800 },
  { name: '320x640', width: 320, height: 640 },
  { name: '1024x420', width: 1024, height: 420 },
];

test('R: at every size the source, toolbar menus, help, Find, Go to line, tables, placement, Connections, dirty confirmation and recovery stay usable without sideways overflow', async ({ page }) => {
  await withProject(page, async (t) => {
    for (const viewport of VIEWPORTS) {
      await test.step(viewport.name, async () => {
        const label = viewport.name;
        await page.setViewportSize({ width: viewport.width, height: viewport.height });
        await t.visit();
        // Keyboard: the opener is reached and pressed.
        await t.opener.focus();
        await page.keyboard.press('Enter');
        await expect(t.dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
        await t.single();
        await t.paste(WRAPPED_SOURCE);
        const sideways = () => page.evaluate(() => {
          const dialog = document.querySelector('#project-note-create-dialog');
          const body = dialog.querySelector('.app-dialog-body');
          return {
            dialog: [dialog, body, dialog.querySelector('#note-form')].some((node) => node.scrollWidth > node.clientWidth + 1),
            document: document.documentElement.scrollWidth > innerWidth + 1,
            left: dialog.getBoundingClientRect().left,
            right: dialog.getBoundingClientRect().right,
          };
        });
        const toolbarFacts = await t.toolbar.evaluate((node) => ({ sideways: node.scrollWidth > node.clientWidth + 1, right: node.getBoundingClientRect().right }));
        expect(toolbarFacts.sideways, label).toBe(false);
        expect(toolbarFacts.right, label).toBeLessThanOrEqual(viewport.width + 0.5);
        // Heading menu by keyboard.
        await t.tool('Heading').focus();
        await page.keyboard.press('Enter');
        const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
        await expect(headingMenu, label).toBeVisible();
        await expect(headingMenu.getByRole('menuitem', { name: 'Heading 6' }), label).toBeInViewport();
        await page.keyboard.press('Escape');
        await expect(headingMenu, label).toBeHidden();
        await expect(t.dialog, label).toBeVisible();
        // Help and Find together, with real typing and a visible caret.
        const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
        if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
        await t.setCaret(WRAPPED_SOURCE.indexOf('Editing line 30'));
        await page.keyboard.press('Control+f');
        const search = t.dialog.locator('#content-editor .cm-search');
        await expect(search.locator('input[name="search"]'), label).toBeVisible();
        await search.locator('input[name="search"]').fill('phrase');
        await search.locator('input[name="replace"]').fill('clause');
        await search.getByRole('button', { name: 'replace all' }).click();
        await expect.poll(t.markdown, label).toContain('a short clause with');
        await page.keyboard.press('Escape');
        await expect(search, label).toHaveCount(0);
        await expect(t.dialog, label).toBeVisible();
        await t.setCaret((await t.markdown()).indexOf('Editing line 30'));
        await page.keyboard.type('Z');
        await frames(page);
        await expect.poll(() => caretVisible(page), label).toBe(true);
        await t.shot(`r-${viewport.name}-find-help.png`);
        // Go to line.
        await t.tool('Go to line').click();
        const lineField = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
        await expect(lineField, label).toBeInViewport();
        await lineField.fill('45');
        await page.keyboard.press('Enter');
        await expect.poll(t.line, label).toBe(45);
        await frames(page);
        await expect.poll(() => caretVisible(page), label).toBe(true);
        // Table controls.
        await t.setCaret((await t.markdown()).length);
        await t.tool('Insert table').click();
        const tablePopup = t.dialog.getByRole('dialog', { name: 'Insert table' });
        await expect(tablePopup, label).toBeVisible();
        await expect(tablePopup.getByLabel('Rows'), label).toBeInViewport();
        await tablePopup.getByLabel('Columns').fill('2');
        await tablePopup.getByLabel('Rows').fill('1');
        await tablePopup.getByLabel('Rows').press('Enter');
        await expect.poll(t.markdown, label).toContain('| Column 1 | Column 2 |');
        await expect(t.tool('Edit table'), label).toBeEnabled();
        // Placement and Connections, by keyboard and pointer.
        await t.locationSummary.scrollIntoViewIfNeeded();
        await t.chooseLocation(CHAPTER);
        await t.chooseAsset();
        await expect(t.assetInput(t.art.id), label).toBeChecked();
        // Create and Close reachable; no sideways overflow anywhere.
        await expect(t.close, label).toBeInViewport();
        await t.create.scrollIntoViewIfNeeded();
        await expect(t.create, label).toBeInViewport();
        const facts = await sideways();
        expect(facts.dialog, `${label}: ${JSON.stringify(facts)}`).toBe(false);
        expect(facts.document, label).toBe(false);
        expect(facts.left, label).toBeGreaterThanOrEqual(-0.5);
        expect(facts.right, label).toBeLessThanOrEqual(viewport.width + 0.5);
        await t.shot(`r-${viewport.name}-placement-connections.png`, t.dialog);
        // The dirty confirmation is reachable and operable by keyboard.
        await page.keyboard.press('Escape');
        await expect(t.confirmation, label).toBeVisible();
        const keep = t.confirmation.getByRole('button', { name: 'Cancel', exact: true });
        await expect(keep, label).toBeInViewport();
        await t.shot(`r-${viewport.name}-dirty-confirmation.png`);
        await keep.click();
        await expect(t.dialog, label).toBeVisible();
        // The recovery panel after a lost answer.
        await t.title.fill(`Responsive ${viewport.name}`);
        await page.route((url) => url.pathname === t.createPath, async (route) => {
          if (route.request().method() !== 'POST') return route.fallback();
          await route.fetch();
          return route.abort('connectionreset');
        }, { times: 1 });
        await t.create.click();
        await expect(t.panel, label).toContainText(PANEL_UNCONFIRMED);
        const check = t.action('Check result');
        await check.scrollIntoViewIfNeeded();
        await expect(check, label).toBeInViewport();
        const after = await sideways();
        expect(after.dialog || after.document, `${label}: ${JSON.stringify(after)}`).toBe(false);
        await t.shot(`r-${viewport.name}-recovery.png`, t.dialog);
        await check.focus();
        await page.keyboard.press('Enter');
        await expect(t.dialog, label).toBeHidden();
        expect(t.notes(`Responsive ${viewport.name}`), label).toHaveLength(1);
      });
    }
    expect(t.creates()).toHaveLength(VIEWPORTS.length);
    expect(t.toastRequests()).toEqual([]);
  });
});
