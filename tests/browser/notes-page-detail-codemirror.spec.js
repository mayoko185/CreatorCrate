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

// Notes Editor WP04A-1: Page Detail → Edit Page on the qualified CodeMirror
// editor (the Project Detail pilot's), through the built client, the real
// dialog binder and the server's persistence. Exact strings throughout: what
// the browser sent, and what SQLite holds afterwards.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04A1_SHOTS
  ? path.resolve(process.env.NOTES_WP04A1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-1/screens/', import.meta.url));

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

const FIXTURES = {
  'CRLF only': '# Title\r\n\r\nParagraph one.\r\nLine two.\r\n',
  'mixed CRLF, LF and CR': '# Mixed\r\nLF line\nCRLF line\r\n\r\nlone CR\rend\n',
  'leading and trailing blank lines': '\n\n\r\nStarts after blank lines\nEnds\n\n\n\r\n',
  'tabs and trailing spaces': '\tIndented\twith tabs   \r\nTrailing spaces   \n  \t  \n',
  'fenced code indentation': '```js\r\nfunction f() {\r\n\tif (x) {\r\n        return 1;   \r\n\t}\r\n}\r\n```\r\n',
  'legacy HTML-like source': 'before\r\n\r\n<br>\r\nafter <br/> <span class="x">kept</span>\r\n',
  empty: '',
};
const lf = (value) => value.replace(/\r\n?/g, '\n');
const esc = (value) => JSON.stringify(value);

// What of the source the writer can see and edit (as M3-QA-F1 measures it).
const sourceFacts = (page) => page.evaluate(() => {
  const host = document.querySelector('#note-edit-dialog #content-editor');
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const body = host.closest('.app-dialog-body');
  const clip = (a, b) => ({ top: Math.max(a.top, b.top), bottom: Math.min(a.bottom, b.bottom), left: Math.max(a.left, b.left), right: Math.min(a.right, b.right) });
  const area = clip(clip(view.scrollDOM.getBoundingClientRect(), body.getBoundingClientRect()), { top: 0, left: 0, bottom: innerHeight, right: innerWidth });
  const { head } = view.state.selection.main;
  const caret = view.coordsAtPos(head);
  const caretVisible = Boolean(caret) && caret.top >= area.top - 0.5 && caret.bottom <= area.bottom + 0.5
    && caret.left >= area.left - 0.5 && caret.left <= area.right + 0.5;
  const dialog = host.closest('dialog');
  const sideways = [dialog, body, dialog.querySelector('#note-form')].filter(Boolean)
    .some((node) => node.scrollWidth > node.clientWidth + 1);
  return {
    line: view.state.doc.lineAt(head).number,
    focused: view.hasFocus,
    visibleHeight: Math.round(Math.max(0, area.bottom - area.top)),
    caretVisible,
    sideways,
    documentSideways: document.documentElement.scrollWidth > innerWidth + 1,
    dialogLeft: dialog.getBoundingClientRect().left,
    dialogRight: dialog.getBoundingClientRect().right,
    viewport: innerWidth,
  };
});
const setCaret = (page, pos) => page.evaluate((at) => {
  const view = document.querySelector('#note-edit-dialog #content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  view.focus();
  view.dispatch({ selection: { anchor: at }, scrollIntoView: true });
}, pos);
const editorFocused = (page) => page.evaluate(() => {
  const host = document.querySelector('#note-edit-dialog #content-editor');
  return Boolean(host?.shadowRoot?.activeElement?.classList.contains('cm-content'));
});

async function withPage(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04a1-'));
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
    const project = projectService.create({ title: 'Alpha Project', status: 'tbd' });
    const other = projectService.create({ title: 'Beta Project', status: 'tbd' });
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    const origin = `http://127.0.0.1:${server.address().port}`;

    const errors = [];
    const consoleErrors = [];
    const posts = [];
    const navigations = [];
    const editorChunks = [];
    let watching = false;
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') consoleErrors.push(message.text()); });
    page.on('request', (request) => { if (request.method() === 'POST') posts.push(request); });
    page.on('response', (response) => {
      if (/\/assets\/notes-editor-codemirror-[^/]+\.js$/.test(new URL(response.url()).pathname)) editorChunks.push(response.status());
    });
    page.on('framenavigated', (frame) => { if (watching && frame === page.mainFrame()) navigations.push(frame.url()); });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });

    const dialog = page.locator('#note-edit-dialog');
    const toolbar = dialog.getByRole('toolbar', { name: 'Markdown formatting' });
    const t = {
      app, db, origin, project, other, book, chapter, noteService, posts, navigations, editorChunks, dialog, toolbar, consoleErrors,
      editor: dialog.locator('#content-editor .cm-content'),
      tool: (name) => toolbar.getByRole('button', { name, exact: true }),
      title: dialog.locator('[name="title"]'),
      save: dialog.getByRole('button', { name: 'Save', exact: true }),
      close: dialog.getByRole('button', { name: 'Close Edit Page' }),
      summary: dialog.locator('[data-dialog-error]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      trigger: page.locator('.page-heading [data-dialog-open="note-edit-dialog"]'),
      projectSummary: dialog.locator('#note-projects-form summary'),
      projectInput: (id) => dialog.locator(`#note-projects-form input[value="${id}"]`),
      create: (name, content, projectIds = [project.id]) => noteService.createNote({ chapterId: chapter.id, title: name, content, projectIds }),
      stored: (note) => noteService.getNote(note.id).content,
      markdown: () => dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      dirty: () => dialog.locator('#note-form').evaluate((form) => !form.__creatorCrateNotesEditor.bodyUnchanged()),
      notePosts: () => posts.filter((request) => /^\/notes\/\d+$/.test(new URL(request.url()).pathname)),
      lastBody: () => {
        const request = t.notePosts().at(-1);
        const body = new URLSearchParams(request.postData() || '');
        return { has: body.has('content'), content: body.get('content'), title: body.get('title'), projectIds: body.getAll('projectIds[]') };
      },
      visit: async (note) => {
        watching = false;
        await page.goto(`${origin}/notes/${note.id}`);
        navigations.length = 0;
        watching = true;
        await page.evaluate(() => { window.__pageDetailDocument = true; });
      },
      kept: async (note) => {
        expect(navigations).toEqual([]);
        expect(await page.evaluate(() => window.__pageDetailDocument === true)).toBe(true);
        expect(new URL(page.url()).pathname).toBe(`/notes/${note.id}`);
      },
      open: async () => {
        await t.trigger.click();
        await expect(dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
      },
      saveAndClose: async () => {
        const before = t.notePosts().length;
        await t.save.click();
        await expect(dialog).toBeHidden();
        expect(t.notePosts().length).toBe(before + 1);
      },
      atEnd: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+End');
        await page.keyboard.insertText(text);
      },
      replaceAll: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+A');
        await page.keyboard.press('Delete');
        if (text) await page.keyboard.insertText(text);
      },
      // Exactly one editor, toolbar, help strip and hidden source textarea.
      single: async () => {
        await expect(dialog.locator('.cm-editor')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-toolbar')).toHaveCount(1);
        await expect(dialog.locator('.notes-cm-help')).toHaveCount(1);
        await expect(dialog.locator('.toastui-editor-defaultUI')).toHaveCount(0);
        await expect(dialog.locator('[data-notes-editor-source]')).toBeHidden();
        expect(await page.locator('.cm-editor').count()).toBe(1);
      },
      violations: () => page.evaluate(() => window.__policyViolations),
      shot: async (name, target = page) => {
        fs.mkdirSync(SHOTS, { recursive: true });
        await target.screenshot({ path: path.join(SHOTS, name) });
      },
    };
    await run(t);
    expect(errors).toEqual([]);
    expect(await t.violations()).toEqual([]);
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test('A/G: Page Detail mounts one CodeMirror editor with the accepted tools, across repeated opens', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withPage(page, async (t) => {
    const source = '# First\n\nAlpha words here.\n\n## Second\n\n```js\nreturn 1;\n```\n\nEnd line\n';
    const note = t.create('Tools Page', source);
    const response = await page.request.get(`${t.origin}/notes/${note.id}`);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit(note);
    await t.open();
    await t.single();
    expect(await t.dialog.locator('#note-form').getAttribute('data-notes-editor-engine')).toBe('codemirror');
    expect(await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.preservesSource)).toBe(true);
    expect(t.editorChunks).toEqual([200]);
    expect(await t.markdown()).toBe(source);
    await expect(t.tool('Undo')).toBeDisabled();
    await expect(t.tool('Redo')).toBeDisabled();
    for (const name of ['Bold', 'Italic', 'Strikethrough', 'Quote', 'Bullet list', 'Numbered list', 'Task list', 'Link',
      'Inline code', 'Code block', 'Horizontal rule', 'Insert table', 'Edit table', 'Go to heading', 'Go to line', 'Find and replace']) {
      await expect(t.tool(name), name).toHaveCount(1);
    }
    await t.shot('a-desktop-open.png', t.dialog);

    // Contextual formatting, Undo and Redo.
    await setCaret(page, source.indexOf('Alpha'));
    await page.keyboard.press('Shift+Control+ArrowRight');
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toContain('**Alpha** words');
    await expect(t.tool('Bold')).toHaveAttribute('aria-pressed', 'true');
    expect(await t.dirty()).toBe(true);
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(source);
    expect(await t.dirty()).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toContain('**Alpha** words');
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(source);

    // Heading navigation.
    await t.tool('Go to heading').click();
    const outline = t.dialog.getByRole('menu', { name: 'Go to heading' });
    await expect(outline).toBeVisible();
    await expect(outline.getByRole('menuitem')).toHaveCount(2);
    await outline.getByRole('menuitem').nth(1).click();
    await expect.poll(async () => (await sourceFacts(page)).line).toBe(5);

    // Go to Line.
    await t.tool('Go to line').click();
    const lineField = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
    await expect(lineField).toBeVisible();
    await lineField.fill('3');
    await page.keyboard.press('Enter');
    await expect(lineField).toHaveCount(0);
    await expect.poll(async () => (await sourceFacts(page)).line).toBe(3);

    // Find and Replace; Escape closes only the panel.
    await page.keyboard.press('Control+f');
    const search = t.dialog.locator('#content-editor .cm-search');
    await expect(search).toBeVisible();
    await search.locator('input[name="search"]').fill('words');
    await search.locator('input[name="replace"]').fill('terms');
    await search.getByRole('button', { name: 'replace all' }).click();
    await expect.poll(t.markdown).toBe(source.replace('words', 'terms'));
    await page.keyboard.press('Escape');
    await expect(search).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(source);

    // Table insertion, structural editing and cell navigation.
    await setCaret(page, source.indexOf('End line') + 'End line'.length);
    await t.tool('Insert table').click();
    const tablePopup = t.dialog.getByRole('dialog', { name: 'Insert table' });
    await tablePopup.getByLabel('Columns').fill('2');
    await tablePopup.getByLabel('Rows').fill('1');
    await tablePopup.getByLabel('Rows').press('Enter');
    await expect.poll(t.markdown).toContain('| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |');
    await page.keyboard.type('Name');
    await page.keyboard.press('Tab');
    // Tab moves to the next cell's start (WP03B-3), selecting nothing.
    await page.keyboard.type('Role');
    await expect.poll(t.markdown).toContain('| Name | RoleColumn 2 |');
    await expect(t.tool('Edit table')).toBeEnabled();
    await t.tool('Edit table').click();
    await t.dialog.getByRole('menu', { name: 'Edit table' }).getByRole('menuitem', { name: 'Insert row below' }).focus();
    await page.keyboard.press('Enter');
    await expect.poll(async () => (await t.markdown()).split('\n').filter((line) => line.startsWith('|')).length).toBe(4);

    // Code indentation: Tab indents a code line, Shift+Tab takes it back.
    await setCaret(page, (await t.markdown()).indexOf('return 1;'));
    await page.keyboard.press('Tab');
    await expect.poll(t.markdown).toMatch(/\n(\t| {2,4})return 1;\n/);
    await page.keyboard.press('Shift+Tab');
    await expect.poll(t.markdown).toMatch(/\nreturn 1;\n/);

    // Keyboard focus escape: Ctrl+M, then Tab leaves the source.
    await setCaret(page, 0);
    expect(await editorFocused(page)).toBe(true);
    await page.keyboard.press('Control+m');
    await page.keyboard.press('Tab');
    expect(await editorFocused(page)).toBe(false);
    await expect(t.dialog).toBeVisible();

    // Contextual help and Keep open.
    const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
    await toggle.click();
    await expect(toggle).toHaveAttribute('aria-expanded', 'true');
    const keep = t.dialog.locator('.notes-cm-help').getByRole('checkbox', { name: 'Keep open' });
    await keep.check();

    // Discard returns the saved Page, and its history with it.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Keep Editing' }).or(t.confirmation.getByRole('button', { name: 'Cancel' })).first().click();
    await expect(t.dialog).toBeVisible();
    expect(await t.dirty()).toBe(true);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.notePosts()).toHaveLength(0);

    // Repeated opening: the same single editor, the saved source, Keep open
    // remembered, one handler per action.
    for (let round = 1; round <= 3; round += 1) {
      await t.open();
      await t.single();
      expect(esc(await t.markdown())).toBe(esc(source));
      expect(await t.dirty()).toBe(false);
      await expect(t.tool('Undo')).toBeDisabled();
      await expect(toggle).toHaveAttribute('aria-expanded', 'true');
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      await expect(t.confirmation).toBeHidden();
    }
    await t.open();
    await setCaret(page, source.indexOf('End line') + 'End line'.length);
    await page.keyboard.type('x');
    await expect.poll(t.markdown).toBe(source.replace('End line', 'End linex'));
    await t.tool('Bold').click();
    // One Bold, one placeholder: no second handler ran.
    await expect.poll(t.markdown).toBe(source.replace('End line', 'End linex**bold text**'));
    await keep.uncheck();
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
    await expect(t.dialog).toBeHidden();

    expect(t.notePosts()).toHaveLength(0);
    expect(t.posts).toHaveLength(0);
    expect(t.editorChunks).toEqual([200]);
    expect(esc(t.stored(note))).toBe(esc(source));
    await t.kept(note);
    expect(t.consoleErrors).toEqual([]);
  });
});

test('B: untouched source stays byte-exact through open/close, title-only and connection-only saves', async ({ page }) => {
  await withPage(page, async (t) => {
    for (const [name, source] of Object.entries(FIXTURES)) {
      await test.step(name, async () => {
        const note = t.create(`Fixture ${name}`, source);
        await t.visit(note);

        // Opened and closed without editing: clean, nothing asked, nothing sent.
        await t.open();
        await t.single();
        expect(esc(await t.markdown())).toBe(esc(lf(source)));
        expect(await t.dirty()).toBe(false);
        const sent = t.notePosts().length;
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
        expect(t.notePosts().length).toBe(sent);
        expect(esc(t.stored(note))).toBe(esc(source));

        // Title only.
        await t.open();
        await t.title.fill(`${note.title} renamed`);
        await t.saveAndClose();
        expect(t.lastBody()).toMatchObject({ has: false, title: `${note.title} renamed` });
        expect(esc(t.stored(note))).toBe(esc(source));
        const [revision] = t.noteService.listNoteRevisions(note.id);
        expect(esc(t.noteService.getNoteRevision(note.id, revision.id).content)).toBe(esc(source));

        // Connections only, through the picker.
        await t.open();
        await t.projectSummary.click();
        await t.projectInput(t.other.id).check();
        await page.keyboard.press('Escape');
        await expect(t.dialog).toBeVisible();
        await t.saveAndClose();
        expect(t.lastBody()).toMatchObject({ has: false });
        expect(t.lastBody().projectIds.sort()).toEqual([String(t.project.id), String(t.other.id)].sort());
        expect(esc(t.stored(note))).toBe(esc(source));
        expect(t.noteService.getNote(note.id).projectIds.sort()).toEqual([t.project.id, t.other.id].sort());

        // Reopened after both saves: the same LF baseline, clean.
        await t.open();
        expect(esc(await t.markdown())).toBe(esc(lf(source)));
        expect(await t.dirty()).toBe(false);
        await expect(t.projectInput(t.other.id)).toBeChecked();
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
        await t.kept(note);
      });
    }
    // Legacy HTML-like source stayed text in the editor; nothing ran.
    expect(t.consoleErrors).toEqual([]);
  });
});

test('C: intentional edits are dirty, undo back to clean, redo, and save exact LF source', async ({ page }) => {
  await withPage(page, async (t) => {
    const source = '# Mixed\r\nLF line\n\tTabbed   \r\n\r\nlone CR\rend\n';
    const note = t.create('Edit Page', source);
    await t.visit(note);
    await t.open();
    await t.atEnd('\tadded  \n\n');
    expect(await t.dirty()).toBe(true);
    await t.tool('Undo').click();
    await expect.poll(t.dirty).toBe(false);
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    // Clean again: Close asks nothing.
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    await t.open();
    await t.atEnd('\tadded  \n\n');
    await t.tool('Undo').click();
    await expect.poll(t.dirty).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.dirty).toBe(true);
    const intended = `${lf(source)}\tadded  \n\n`;
    expect(esc(await t.markdown())).toBe(esc(intended));
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: intended });
    expect(esc(t.stored(note))).toBe(esc(intended));
    const revisions = t.noteService.listNoteRevisions(note.id);
    expect(revisions).toHaveLength(1);
    expect(esc(t.noteService.getNoteRevision(note.id, revisions[0].id).content)).toBe(esc(source));
    await expect(page.locator('.notes-revision-history a', { hasText: 'View' })).toHaveCount(1);
    await expect(page.locator('.notes-content')).toContainText('added');

    // Reopened cleanly; an unchanged save writes nothing new.
    await t.open();
    expect(esc(await t.markdown())).toBe(esc(intended));
    expect(await t.dirty()).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(intended));
    expect(t.noteService.listNoteRevisions(note.id)).toHaveLength(1);
    await t.kept(note);
  });
});

test('D: an explicitly empty body is sent and kept; a refusal keeps the draft, connections and history', async ({ page }) => {
  await withPage(page, async (t) => {
    const source = 'Has body\r\n';
    const note = t.create('Empty Page', source);
    await t.visit(note);

    // Refusal: no title, an edited body and a new connection.
    await t.open();
    await t.title.fill('');
    await t.atEnd('draft ');
    await t.projectSummary.click();
    await t.projectInput(t.other.id).check();
    await page.keyboard.press('Escape');
    await t.save.click();
    await expect(t.dialog.locator('#note-edit-title-error')).toHaveText('Title is required.');
    await expect(t.title).toBeFocused();
    await t.single();
    expect(await t.markdown()).toBe('Has body\ndraft ');
    await expect(t.projectInput(t.other.id)).toBeChecked();
    await expect(t.tool('Undo')).toBeEnabled();
    expect(esc(t.stored(note))).toBe(esc(source));
    await t.kept(note);
    // History survives the refusal: Undo still takes the typing back.
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe('Has body\n');

    // Explicitly empty.
    await t.title.fill('Empty Page');
    await t.replaceAll('');
    expect(await t.markdown()).toBe('');
    expect(await t.dirty()).toBe(true);
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: '' });
    expect(esc(t.stored(note))).toBe(esc(''));
    expect(t.noteService.getNote(note.id).projectIds.sort()).toEqual([t.project.id, t.other.id].sort());
    await expect(page.locator('.notes-page-detail-content')).toContainText('No content yet.');

    // Empty is a saved body like any other: a title-only save leaves it out.
    await t.open();
    expect(await t.dirty()).toBe(false);
    await t.title.fill('Still empty');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Still empty' });
    expect(esc(t.stored(note))).toBe(esc(''));
    await t.kept(note);
  });
});

test('E: a delayed save holds the form; a failed save keeps the draft; a retry saves exactly', async ({ page }) => {
  await withPage(page, async (t) => {
    const source = 'line one\r\nline two\r\n';
    const note = t.create('Pending Page', source);
    await t.visit(note);
    await t.open();
    await t.atEnd('three');
    const intended = 'line one\nline two\nthree';

    // Delayed: the request is held while the user tries to edit and dismiss.
    let release;
    const gate = new Promise((resolve) => { release = resolve; });
    let arrived;
    const arrival = new Promise((resolve) => { arrived = resolve; });
    await page.route(`**/notes/${note.id}`, async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      arrived();
      await gate;
      return route.continue();
    }, { times: 1 });
    await t.save.click();
    await arrival;
    await expect(t.save).toBeDisabled();
    await t.editor.click({ force: true });
    await page.keyboard.type('LATE');
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeVisible();
    await t.save.click({ force: true });
    expect(await t.markdown()).toBe(intended);
    expect(t.notePosts()).toHaveLength(1);
    release();
    await expect(t.dialog).toBeHidden();
    expect(t.notePosts()).toHaveLength(1);
    expect(esc(t.stored(note))).toBe(esc(intended));

    // Failed: the answer is lost; the draft and its exact intent stay.
    await t.open();
    await t.atEnd('\n\tfour  ');
    const second = `${intended}\n\tfour  `;
    await page.route(`**/notes/${note.id}`, (route) => (route.request().method() === 'POST'
      ? route.abort('connectionreset') : route.fallback()), { times: 1 });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved. Your draft is kept here');
    await expect(t.dialog).toBeVisible();
    await t.single();
    expect(await t.markdown()).toBe(second);
    expect(esc(t.stored(note))).toBe(esc(intended));
    // Newer local edit during recovery, then the retry.
    await t.atEnd('!');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: `${second}!` });
    expect(esc(t.stored(note))).toBe(esc(`${second}!`));
    expect(t.notePosts()).toHaveLength(3);
    await t.kept(note);
    // The aborted request's console noise is the only console error.
    expect(t.consoleErrors.every((text) => /Failed to load resource|ERR_CONNECTION_RESET/.test(text))).toBe(true);
  });
});

test('F: connections change through the picker, save with the body, and follow revision rules', async ({ page }) => {
  await withPage(page, async (t) => {
    const source = 'Connected\r\n';
    const note = t.create('Connected Page', source);
    await t.visit(note);
    await expect(page.locator('.notes-detail-projects a')).toHaveText(['Alpha Project']);
    await t.open();
    await expect(t.projectInput(t.project.id)).toBeChecked();
    await t.projectSummary.click();
    await t.projectInput(t.project.id).uncheck();
    await t.projectInput(t.other.id).check();
    await page.keyboard.press('Escape');
    await t.atEnd('more');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: 'Connected\nmore', projectIds: [String(t.other.id)] });
    expect(t.noteService.getNote(note.id)).toMatchObject({ content: 'Connected\nmore', projectIds: [t.other.id] });
    await expect(page.locator('.notes-detail-projects a')).toHaveText(['Beta Project']);
    const revisions = t.noteService.listNoteRevisions(note.id);
    expect(revisions).toHaveLength(1);
    const revision = t.noteService.getNoteRevision(note.id, revisions[0].id);
    expect(esc(revision.content)).toBe(esc(source));
    expect(revision.projectIds).toEqual([t.project.id]);
    await expect(page.locator('.notes-revision-history a', { hasText: 'View' })).toHaveCount(1);

    // Reopened: the saved connections.
    await t.open();
    await expect(t.projectInput(t.other.id)).toBeChecked();
    await expect(t.projectInput(t.project.id)).not.toBeChecked();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    // The earlier revision is still readable, with its exact source.
    await page.goto(`${t.origin}/notes/${note.id}/revisions/${revisions[0].id}`);
    await expect(page.locator('.notes-content')).toContainText('Connected');
  });
});

const VIEWPORTS = [
  { name: 'desktop', width: 1280, height: 900 },
  { name: '390', width: 390, height: 844 },
  { name: '320x640', width: 320, height: 640 },
  { name: '1024x420', width: 1024, height: 420 },
];
const LONG_SOURCE = Array.from({ length: 50 }, (_, i) => `Editing line ${String(i + 1).padStart(2, '0')} has ordinary Markdown text.`).join('\n');

test('H: the Page Detail dialog keeps a usable source with Find and help at desktop and compact sizes', async ({ page }) => {
  await withPage(page, async (t) => {
    const note = t.create('Responsive Page', LONG_SOURCE);
    for (const viewport of VIEWPORTS) {
      await test.step(viewport.name, async () => {
        await page.setViewportSize({ width: viewport.width, height: viewport.height });
        await t.visit(note);
        await t.open();
        await t.single();
        const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
        if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
        await setCaret(page, LONG_SOURCE.indexOf('Editing line 30'));
        await page.keyboard.press('Control+f');
        await expect(t.dialog.locator('#content-editor .cm-search input[name="search"]')).toBeVisible();
        await t.editor.click();
        await setCaret(page, LONG_SOURCE.indexOf('Editing line 30'));
        // As the writer types (M3-QA-F1): the caret's line is brought into view.
        await page.keyboard.type('Z');
        await expect.poll(async () => (await sourceFacts(page)).caretVisible).toBe(true);
        await page.keyboard.press('Control+z');
        await expect.poll(t.markdown).toBe(LONG_SOURCE);
        const facts = await sourceFacts(page);
        expect(facts.focused, viewport.name).toBe(true);
        expect(facts.visibleHeight, viewport.name).toBeGreaterThanOrEqual(60);
        expect(facts.sideways, viewport.name).toBe(false);
        expect(facts.documentSideways, viewport.name).toBe(false);
        expect(facts.dialogLeft, viewport.name).toBeGreaterThanOrEqual(-0.5);
        expect(facts.dialogRight, viewport.name).toBeLessThanOrEqual(viewport.width + 0.5);
        await t.shot(`h-${viewport.name}-find-help.png`);

        // Go to Line stays visible and usable.
        await page.keyboard.press('Escape');
        await t.tool('Go to line').click();
        const lineField = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
        await expect(lineField).toBeVisible();
        await expect(lineField).toBeInViewport();
        await lineField.fill('45');
        await page.keyboard.press('Enter');
        await expect.poll(async () => (await sourceFacts(page)).line).toBe(45);
        await expect.poll(async () => (await sourceFacts(page)).caretVisible).toBe(true);
        await toggle.click();
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
      });
    }
    expect(t.posts).toHaveLength(0);
  });
});

// WP04A-1-F1: with no fetch, Page Detail's Edit Page refuses its native
// submission exactly as the Project Detail pilot does (the browser's own form
// encoding would send an edited LF body as CRLF). Nothing is sent, the dialog,
// draft, connections, dirty state and history stay, and once fetch is back a
// retry saves the kept draft exactly.
const NATIVE_REFUSAL = 'Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.';

test('K: without fetch, Page Detail refuses native submission, keeps the draft, and a retry saves exactly', async ({ page }) => {
  await withPage(page, async (t) => {
    const dropFetch = () => page.evaluate(() => { window.__fetch = window.fetch; window.fetch = undefined; });
    const restoreFetch = () => page.evaluate(() => { window.fetch = window.__fetch; });
    const refused = async (note, label) => {
      const before = t.posts.length;
      await t.save.click();
      await expect(t.summary, label).toContainText(NATIVE_REFUSAL);
      await page.waitForTimeout(400);
      expect(t.posts.length, label).toBe(before);
      await expect(t.dialog, label).toBeVisible();
      await expect(t.save, label).toBeEnabled();
      await t.single();
      await t.kept(note);
    };

    // A: a clean body with a title-only change (untouched mixed endings).
    const mixed = '# Mixed\r\nLF line\nCRLF line\r\n\r\nlone CR\rend\n';
    const a = t.create('Title Page', mixed);
    await t.visit(a);
    await t.open();
    await dropFetch();
    await t.title.fill('Title Page renamed');
    await refused(a, 'A');
    await expect(t.title).toHaveValue('Title Page renamed');
    expect(await t.dirty()).toBe(false);
    expect(esc(await t.markdown())).toBe(esc(lf(mixed)));
    expect(esc(t.stored(a))).toBe(esc(mixed));
    expect(t.noteService.getNote(a.id).title).toBe('Title Page');
    await t.shot('k-a-title-only-refused.png', t.dialog);
    // E (title-only): the retry leaves the untouched body out; byte-exact.
    await restoreFetch();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Title Page renamed' });
    expect(esc(t.stored(a))).toBe(esc(mixed));
    expect(t.noteService.getNote(a.id).title).toBe('Title Page renamed');
    await t.kept(a);

    // B: an intentionally edited body; history survives the refusal.
    const crlf = 'line one\r\nline two\r\n';
    const b = t.create('Body Page', crlf);
    await t.visit(b);
    await t.open();
    await dropFetch();
    await t.atEnd('\tadded  ');
    const edited = `${lf(crlf)}\tadded  `;
    await refused(b, 'B');
    expect(esc(await t.markdown())).toBe(esc(edited));
    expect(await t.dirty()).toBe(true);
    expect(esc(t.stored(b))).toBe(esc(crlf));
    await expect(t.tool('Undo')).toBeEnabled();
    await t.tool('Undo').click();
    await expect.poll(t.dirty).toBe(false);
    await expect(t.tool('Redo')).toBeEnabled();
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe(edited);
    expect(await t.dirty()).toBe(true);
    // Refused again after Undo/Redo: still nothing sent.
    await refused(b, 'B again');
    // E (edited): restored fetch sends the kept draft as exact LF.
    await restoreFetch();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: edited });
    expect(esc(t.stored(b))).toBe(esc(edited));
    await t.kept(b);
    await t.open();
    expect(await t.dirty()).toBe(false);
    await t.close.click();
    await expect(t.dialog).toBeHidden();

    // C: title, Markdown and Connections together.
    const c = t.create('Combined Page', 'Combined\r\n');
    await t.visit(c);
    await t.open();
    await dropFetch();
    await t.title.fill('Combined renamed');
    await t.atEnd('more');
    await t.projectSummary.click();
    await t.projectInput(t.other.id).check();
    await page.keyboard.press('Escape');
    await refused(c, 'C');
    await expect(t.title).toHaveValue('Combined renamed');
    expect(esc(await t.markdown())).toBe(esc('Combined\nmore'));
    await expect(t.projectInput(t.project.id)).toBeChecked();
    await expect(t.projectInput(t.other.id)).toBeChecked();
    await expect(t.tool('Undo')).toBeEnabled();
    expect(t.noteService.getNote(c.id)).toMatchObject({ title: 'Combined Page', content: 'Combined\r\n', projectIds: [t.project.id] });
    await t.shot('k-c-combined-refused.png', t.dialog);
    // Closing still guards the kept draft.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.confirmation).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await restoreFetch();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: 'Combined\nmore', title: 'Combined renamed' });
    expect(t.lastBody().projectIds.sort()).toEqual([String(t.project.id), String(t.other.id)].sort());
    expect(t.noteService.getNote(c.id).content).toBe('Combined\nmore');
    expect(t.noteService.getNote(c.id).projectIds.sort()).toEqual([t.project.id, t.other.id].sort());

    // D: an intentionally emptied body is a draft, refused, then sent as ''.
    const d = t.create('Emptied Page', 'Has body\r\n');
    await t.visit(d);
    await t.open();
    await dropFetch();
    await t.replaceAll('');
    await refused(d, 'D');
    expect(await t.markdown()).toBe('');
    expect(await t.dirty()).toBe(true);
    expect(esc(t.stored(d))).toBe(esc('Has body\r\n'));
    await expect(t.tool('Undo')).toBeEnabled();
    await restoreFetch();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: '' });
    expect(esc(t.stored(d))).toBe(esc(''));
    // Then clean: a title-only save leaves the empty body out.
    await t.open();
    expect(await t.dirty()).toBe(false);
    await t.title.fill('Emptied renamed');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Emptied renamed' });
    expect(esc(t.stored(d))).toBe(esc(''));
    await t.kept(d);
    expect(t.consoleErrors).toEqual([]);
  });
});

test('I: the Project Detail pilot still mounts CodeMirror, keeps exact source and fits 320px', async ({ page }) => {
  await withPage(page, async (t) => {
    const source = '# Pilot\r\n\r\n\ttab  \r\n';
    const note = t.create('Pilot Page', source);
    const hostPath = `/projects/${t.project.id}`;
    await page.goto(t.origin + hostPath);
    await expect(page.locator('[data-project-related-note-editor][data-project-related-note-editor-bound="true"]')).toBeAttached();
    const edit = page.locator(`[data-project-related-note-edit="${note.id}"]`);
    for (let round = 1; round <= 2; round += 1) {
      await edit.click();
      await expect(t.dialog).toBeVisible();
      await expect(t.editor).toBeVisible();
      await t.single();
      expect(esc(await t.markdown())).toBe(esc(lf(source)));
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    await edit.click();
    await expect(t.editor).toBeVisible();
    await t.title.fill('Pilot renamed');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Pilot renamed' });
    expect(esc(t.stored(note))).toBe(esc(source));

    // Without fetch, the pilot still refuses its native submission.
    await edit.click();
    await expect(t.editor).toBeVisible();
    await page.evaluate(() => { window.__fetch = window.fetch; window.fetch = undefined; });
    await t.title.fill('Pilot native');
    await t.save.click();
    await expect(t.summary).toContainText('Could not save: this browser cannot send the change from here.');
    await page.evaluate(() => { window.fetch = window.__fetch; });
    await t.title.fill('Pilot renamed');
    await t.close.click();
    await expect(t.dialog).toBeHidden();

    await page.setViewportSize({ width: 320, height: 640 });
    await edit.click();
    await expect(t.editor).toBeVisible();
    const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
    if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
    await page.keyboard.press('Control+f');
    await t.editor.click();
    const facts = await sourceFacts(page);
    expect(facts.sideways).toBe(false);
    expect(facts.documentSideways).toBe(false);
    expect(facts.visibleHeight).toBeGreaterThanOrEqual(60);
    await t.shot('i-pilot-320-find-help.png');
    expect(t.notePosts()).toHaveLength(1);
    expect(t.noteService.getNote(note.id).title).toBe('Pilot renamed');
  });
});

// WP04A-3 supersedes J's Project Create Note expectation: it is migrated too.
// WP04A-4 supersedes its direct-form expectation: the standalone /notes/new and
// /notes/:id/edit forms are migrated too, so no Notes form keeps Toast UI.
test('J: Book/Chapter New Page, Project Create Note and the direct forms are all migrated', async ({ page }) => {
  await withPage(page, async (t) => {
    const note = t.create('Direct Page', 'Direct body');
    const codeMirrorOnly = async (dialog, label) => {
      await expect(dialog.locator('.cm-editor'), label).toHaveCount(1);
      await expect(dialog.locator('.toastui-editor-defaultUI'), label).toHaveCount(0);
      expect(await dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.preservesSource), label).toBe(true);
      expect(await dialog.locator('#note-form').getAttribute('data-notes-editor-engine'), label).toBe('codemirror');
    };
    // WP04A-2: Book and Chapter New Page are migrated to CodeMirror.
    for (const hostPath of [`/notes/books/${t.book.id}`, `/notes/chapters/${t.chapter.id}`]) {
      await page.goto(t.origin + hostPath);
      await page.locator('.page-heading [data-dialog-open="note-create-dialog"]').first().click();
      const dialog = page.locator('#note-create-dialog');
      await expect(dialog).toBeVisible();
      await expect(dialog.locator('.cm-editor'), hostPath).toHaveCount(1);
      await expect(dialog.locator('.toastui-editor-defaultUI'), hostPath).toHaveCount(0);
      expect(await dialog.locator('#note-form').getAttribute('data-notes-editor-engine'), hostPath).toBe('codemirror');
    }
    await page.goto(`${t.origin}/projects/${t.project.id}`);
    await page.locator('[data-project-related-note-create]').first().click();
    const create = page.locator('#project-note-create-dialog');
    await expect(create).toBeVisible();
    // WP04A-3: Project Create Note is migrated to CodeMirror, as new content.
    await expect(create.locator('.cm-editor'), 'Project Create Note').toHaveCount(1);
    await expect(create.locator('.toastui-editor-defaultUI'), 'Project Create Note').toHaveCount(0);
    expect(await create.locator('#note-form').getAttribute('data-notes-editor-engine')).toBe('codemirror');
    expect(await create.locator('#note-form').evaluate((form) => ({
      preservesSource: form.__creatorCrateNotesEditor.preservesSource,
      createsContent: form.__creatorCrateNotesEditor.createsContent,
    }))).toEqual({ preservesSource: true, createsContent: true });
    for (const direct of [`/notes/new?chapterId=${t.chapter.id}`, `/notes/${note.id}/edit`]) {
      await page.goto(t.origin + direct);
      const dialog = page.locator('#note-create-dialog[open], #note-edit-dialog[open]');
      await expect(dialog).toBeVisible();
      await codeMirrorOnly(dialog, direct);
    }
    // No Page was written. WP04A-F1: an ordinary standalone New Page visit
    // issues no creation key, so script has nothing to close: no POST at all.
    await page.waitForTimeout(300);
    expect(t.posts.map((request) => new URL(request.url()).pathname)).toEqual([]);
  });
});

// WP04A-1-F2 (A): Project Detail removes a closed Create Note dialog at once.
// An editor load still under way for it builds nothing on the removed form;
// the Related Note edited meanwhile gets its CodeMirror editor, draft and
// history, and a Create Note opened afterwards still gets its editor.
// WP04A-3: Create Note now loads the same CodeMirror chunk as Edit Page (the
// Toast UI chunk this test used to hold is no longer requested), so the held
// load is that shared chunk, and Edit's textarea draft is typed while it is
// held.
test('L: a delayed editor load builds no editor on a removed Create Note; the next one initializes', async ({ page }) => {
  await withPage(page, async (t) => {
    const note = t.create('Replacement Page', 'Replacement source');
    let startedResolve;
    let release;
    const started = new Promise((resolve) => { startedResolve = resolve; });
    const hold = new Promise((resolve) => { release = resolve; });
    const toastRequests = [];
    page.on('request', (request) => { if (/\/vite\/assets\/esm-[^/]+\.js$/.test(new URL(request.url()).pathname)) toastRequests.push(request.url()); });
    await page.route('**/vite/assets/notes-editor-codemirror-*.js', async (route) => {
      startedResolve();
      await hold;
      return route.continue();
    });
    try {
      await page.goto(`${t.origin}/projects/${t.project.id}`);
      await page.locator('[data-project-related-note-create]').first().click();
      const create = page.locator('#project-note-create-dialog');
      await expect(create).toBeVisible();
      await started;
      await create.locator('#note-form').evaluate((form) => {
        window.__obsoleteForm = form;
        window.__lateMounts = [];
        const editor = form.__creatorCrateNotesEditor;
        const attach = editor.attach;
        editor.attach = function lateAttach(next) {
          window.__lateMounts.push({ connected: form.isConnected });
          return attach.call(this, next);
        };
      });
      await create.getByRole('button', { name: 'Close Create Note' }).click();
      await expect(create).toBeHidden();
      await page.locator(`[data-project-related-note-edit="${note.id}"]`).click();
      await expect(t.dialog).toBeVisible();
      expect(await page.evaluate(() => window.__obsoleteForm.isConnected)).toBe(false);
      // Edit's own editor waits on the same held load: its textarea is the draft.
      const source = t.dialog.locator('[data-notes-editor-source]');
      await expect(source).toBeVisible();
      await source.fill('Replacement source draft');
      const draft = 'Replacement source draft';

      release();
      await expect(t.editor).toBeVisible();
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

      // The current CodeMirror editor, its draft, dirty state.
      await t.single();
      expect(await t.markdown()).toBe(draft);
      expect(await t.dirty()).toBe(true);
      await t.atEnd(' more');
      await expect(t.tool('Undo')).toBeEnabled();
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(draft);
      await expect(t.tool('Redo')).toBeEnabled();
      await t.close.click();
      await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
      await expect(t.dialog).toBeHidden();

      // A current Create Note initializes from the loaded engine; by then the
      // obsolete form's turn (queued first on the same load) has passed.
      await page.locator('[data-project-related-note-create]').first().click();
      await expect(create).toBeVisible();
      await expect(create.locator('.cm-editor')).toHaveCount(1);
      await expect(create.locator('.cm-content')).toBeVisible();
      const obsolete = await page.evaluate(() => {
        const form = window.__obsoleteForm;
        return {
          connected: form.isConnected,
          editorNodes: form.querySelectorAll('.cm-editor, .toastui-editor-defaultUI').length,
          shadow: Boolean(form.querySelector('[data-notes-editor-host]').shadowRoot),
          bound: form.dataset.notesEditorBound ?? null,
          textareaHidden: form.querySelector('[data-notes-editor-source]').hidden,
          lateMounts: window.__lateMounts,
        };
      });
      console.log('L obsolete form', JSON.stringify(obsolete));
      expect(obsolete).toEqual({ connected: false, editorNodes: 0, shadow: false, bound: null, textareaHidden: false, lateMounts: [] });
      expect(await page.locator('.cm-editor').count()).toBe(1);
      expect(toastRequests).toEqual([]);
      await create.getByRole('button', { name: 'Close Create Note' }).click();
      await expect(create).toBeHidden();
      expect(t.posts).toHaveLength(0);
      expect(t.consoleErrors).toEqual([]);
    } finally {
      release();
    }
  });
});

// WP04A-1-F2 (B): the caret the writer sees is the one CodeMirror draws. At a
// soft wrap, End leaves the cursor at the end of the upper visual row
// (assoc -1); the position's other side, the start of the next row, is not
// where it is drawn. Every clipping box between the source and the window is
// measured against that drawn caret.
const caretFacts = (page) => page.evaluate(() => {
  const host = document.querySelector('#note-edit-dialog #content-editor');
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const box = (b) => ({ top: b.top, bottom: b.bottom, left: b.left, right: b.right });
  const { head, assoc } = view.state.selection.main;
  const drawn = [...host.shadowRoot.querySelectorAll('.cm-cursorLayer .cm-cursor')]
    .map((cursor) => box(cursor.getBoundingClientRect()))
    .filter((rect) => rect.bottom > rect.top);
  const atAssoc = view.coordsAtPos(head, assoc || 1);
  let clip = { top: 0, left: 0, bottom: innerHeight, right: innerWidth };
  const clippers = [];
  for (let node = view.scrollDOM; node;) {
    if (node.nodeType === 1 && (node === view.scrollDOM || getComputedStyle(node).overflowY !== 'visible')) {
      const rect = node.getBoundingClientRect();
      clippers.push({ name: node.className.split(' ')[0] || node.tagName, top: rect.top, bottom: rect.bottom, scrollTop: node.scrollTop });
      clip = { top: Math.max(clip.top, rect.top), bottom: Math.min(clip.bottom, rect.bottom), left: Math.max(clip.left, rect.left), right: Math.min(clip.right, rect.right) };
    }
    node = node.parentNode instanceof ShadowRoot ? node.parentNode.host : node.parentElement;
  }
  const caret = drawn[0] || null;
  const inside = (rect) => Boolean(rect) && rect.top >= clip.top - 0.5 && rect.bottom <= clip.bottom + 0.5
    && rect.left >= clip.left - 0.5 && rect.right <= clip.right + 0.5;
  return {
    line: view.state.doc.lineAt(head).number,
    head,
    assoc,
    focused: view.hasFocus,
    drawnCount: drawn.length,
    caret,
    atAssoc: atAssoc && box(atAssoc),
    clip,
    visible: inside(caret),
    sourceScrollTop: view.scrollDOM.scrollTop,
    dialogScrollTop: host.closest('.app-dialog-body').scrollTop,
    clippers,
  };
});
const frames = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const WRAPPED_SOURCE = Array.from({ length: 55 }, (_, i) => `Editing line ${i + 1}: ${'a short phrase with wrapped words '.repeat(4)}`).join('\n');
const openHelp = async (t) => {
  const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
  if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
  return toggle;
};
const goToLine = async (t, page, line) => {
  await t.tool('Go to line').click();
  await t.dialog.locator('#content-editor .cm-goto-line input[name="line"]').fill(String(line));
  await page.keyboard.press('Enter');
  await expect.poll(async () => (await caretFacts(page)).line).toBe(line);
};
// After a trusted key: the drawn caret is whole inside every clipping box,
// and it is where CodeMirror places the selection's own side.
const keyVisible = async (page, key, label) => {
  await page.keyboard.press(key);
  await frames(page);
  const facts = await caretFacts(page);
  expect(facts.focused, label).toBe(true);
  expect(facts.drawnCount, label).toBe(1);
  expect(facts.visible, `${label}: ${JSON.stringify(facts)}`).toBe(true);
  expect(Math.abs(facts.caret.top - facts.atAssoc.top), label).toBeLessThanOrEqual(1);
  return facts;
};

test('M: trusted ArrowDown and End keep the whole drawn caret visible on both hosts at 390 x 800 with Find and help open', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await withPage(page, async (t) => {
    const note = t.create('Caret Page', WRAPPED_SOURCE);
    const evidence = {};
    for (const host of ['page', 'pilot']) {
      if (host === 'page') {
        await t.visit(note);
        await t.open();
      } else {
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await page.goto(`${t.origin}/projects/${t.project.id}`);
        await page.locator(`[data-project-related-note-edit="${note.id}"]`).click();
        await expect(t.editor).toBeVisible();
      }
      await t.single();
      await openHelp(t);
      await goToLine(t, page, 30);
      await page.keyboard.press('Control+f');
      await expect(t.dialog.locator('#content-editor .cm-search input[name="search"]')).toBeVisible();
      // Shift+Tab leaves Find for the control before it; the key press on the
      // source then focuses it, as the R1 reproduction did.
      await page.keyboard.press('Shift+Tab');
      await t.editor.focus();
      expect(await editorFocused(page), host).toBe(true);
      const down = await keyVisible(page, 'ArrowDown', `${host} ArrowDown`);
      const end = await keyVisible(page, 'End', `${host} End`);
      // End stops at the soft wrap: the drawn caret ends the upper row.
      expect(end.assoc, host).toBe(-1);
      expect(end.caret.top, host).toBe(down.caret.top);
      await t.shot(`m-390-${host}-keyboard-caret.png`, t.dialog);
      evidence[host] = { down, end };
      // Movement alone changes no source, dirty state or history.
      expect(await t.markdown(), host).toBe(WRAPPED_SOURCE);
      expect(await t.dirty(), host).toBe(false);
      await expect(t.tool('Undo'), host).toBeDisabled();
    }
    console.log('M 390 caret evidence', JSON.stringify(evidence));
    expect(t.posts).toHaveLength(0);
  });
});

test('M: wrapped-row keys, Home and End keep the caret visible with Find or help closed, at 320, 390 and 1024 x 420; user scrolling and focus escape stay the writer’s', async ({ page }) => {
  await withPage(page, async (t) => {
    const note = t.create('Caret Matrix', WRAPPED_SOURCE);
    const sizes = [
      { name: '320x640', width: 320, height: 640 },
      { name: '390x800', width: 390, height: 800 },
      { name: '1024x420', width: 1024, height: 420 },
    ];
    const layouts = [
      { name: 'find+help', find: true, help: true },
      { name: 'find only', find: true, help: false },
      { name: 'help only', find: false, help: true },
    ];
    for (const size of sizes) {
      for (const layout of layouts) {
        const label = `${size.name} ${layout.name}`;
        await test.step(label, async () => {
          await page.setViewportSize({ width: size.width, height: size.height });
          await t.visit(note);
          await t.open();
          const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
          const expanded = (await toggle.getAttribute('aria-expanded')) === 'true';
          if (expanded !== layout.help) await toggle.click();
          await goToLine(t, page, 30);
          if (layout.find) {
            await page.keyboard.press('Control+f');
            await expect(t.dialog.locator('#content-editor .cm-search input[name="search"]')).toBeVisible();
            await page.keyboard.press('Shift+Tab');
            await t.editor.focus();
          }
          expect(await editorFocused(page), label).toBe(true);
          for (const key of ['ArrowDown', 'ArrowDown', 'End', 'ArrowDown', 'ArrowDown', 'Home', 'ArrowUp', 'End', 'ArrowUp', 'ArrowUp', 'Home']) {
            await keyVisible(page, key, `${label} ${key}`);
          }
          const facts = await sourceFacts(page);
          expect(facts.sideways, label).toBe(false);
          expect(facts.documentSideways, label).toBe(false);
          expect(facts.dialogLeft, label).toBeGreaterThanOrEqual(-0.5);
          expect(facts.dialogRight, label).toBeLessThanOrEqual(size.width + 0.5);
          if (layout.find && layout.help) await t.shot(`m-${size.name}-find-help.png`, t.dialog);
          // Keyboard focus escape: Tab leaves the source, which keeps its
          // scroll; the dialog shows the newly focused control as the browser
          // does, and then nothing pulls either back to the caret.
          const before = await caretFacts(page);
          await page.keyboard.press('Tab');
          await frames(page);
          expect(await editorFocused(page), label).toBe(false);
          const after = await caretFacts(page);
          expect(after.sourceScrollTop, label).toBe(before.sourceScrollTop);
          await frames(page);
          const later = await caretFacts(page);
          expect(later.sourceScrollTop, label).toBe(after.sourceScrollTop);
          expect(later.dialogScrollTop, label).toBe(after.dialogScrollTop);
          // The writer's own scrolling of the source stays where they put it.
          const scrollerLocator = t.dialog.locator('#content-editor .cm-scroller');
          await scrollerLocator.scrollIntoViewIfNeeded();
          const scroller = await scrollerLocator.boundingBox();
          const pointY = Math.max(scroller.y, 0) + Math.min(20, scroller.height / 2);
          await page.mouse.move(scroller.x + scroller.width / 2, pointY);
          await page.mouse.wheel(0, -120);
          await expect.poll(async () => (await caretFacts(page)).sourceScrollTop, label).toBeLessThan(before.sourceScrollTop);
          const scrolled = (await caretFacts(page)).sourceScrollTop;
          await frames(page);
          expect((await caretFacts(page)).sourceScrollTop, label).toBe(scrolled);
          expect(await t.markdown(), label).toBe(WRAPPED_SOURCE);
          expect(await t.dirty(), label).toBe(false);
          await t.close.click();
          await expect(t.dialog).toBeHidden();
          await expect(t.confirmation).toBeHidden();
        });
      }
    }
    expect(t.posts).toHaveLength(0);
  });
});
