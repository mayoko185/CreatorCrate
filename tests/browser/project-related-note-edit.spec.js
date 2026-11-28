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
import { createAssetRepository } from '../../src/data/asset-repository.js';
import { createMarkdownRenderer } from '../../src/services/markdown-renderer.js';

// CreatorCrate's own renderer, for the meaning of the Markdown the editor writes.
const { renderMarkdown } = createMarkdownRenderer();

// WP4: Edit on a Project Detail Related Notes card opens the Notes Edit Page
// dialog in place. Each Edit reads GET /notes/:id and mounts that Page's own
// dialog, so Save, Move, Delete, the editor and the unsaved-changes guard are the
// Notes ones. Project Detail is never navigated (except by Delete, which goes to
// the Page's parent with Undo, as on Page Detail), one dialog is mounted at a
// time, and an acknowledged save or move is announced for WP5. The real editor
// exists only in the built client, so these tests run against it. Here the
// editor is the CodeMirror 6 Markdown source editor (Notes Editor WP01 pilot),
// mounted in the Notes host's shadow root under a CreatorCrate toolbar. Page
// Detail's own Notes dialog moved to it too (WP04A-1), and WP04B removed the
// legacy Toast UI editor, so it is the only enhanced Notes editor.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const COMMITTED = 'creatorcrate:note-edit-committed';

async function withProject(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-related-note-edit-'));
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
    const otherChapter = chapterService.createChapter({ bookId: book.id, title: 'Second Chapter' });
    const alpha = noteService.createNote({ chapterId: chapter.id, title: 'Alpha Page', content: 'Alpha body', projectIds: [project.id] });
    const beta = noteService.createNote({ chapterId: chapter.id, title: 'Beta Page', content: 'Beta body', projectIds: [project.id] });
    const art = createAssetRepository(db).upsert(project.id, 'art/cover.png', {
      filename: 'cover.png', extension: 'png', mimeType: 'image/png', sizeBytes: 4096, modifiedAt: '2026-08-06 12:00:00',
    });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const hostPath = `/projects/${project.id}`;

    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const log = { navigations: [], posts: [], gets: [], refreshes: [], projectPosts: [] };
    let visited = false;
    page.on('framenavigated', (frame) => {
      if (visited && frame === page.mainFrame()) log.navigations.push(frame.url());
    });
    page.on('request', (request) => {
      const { pathname } = new URL(request.url());
      if (pathname === hostPath && request.resourceType() === 'fetch') log.refreshes.push(request.method());
      if (pathname.startsWith(`${hostPath}/`) && request.method() === 'POST') log.projectPosts.push(pathname);
      if (!/^\/notes\/\d+$/.test(pathname)) return;
      if (request.method() === 'POST') log.posts.push(request);
      if (request.method() === 'GET' && request.resourceType() === 'fetch') log.gets.push(pathname);
    });

    const dialog = page.locator('#note-edit-dialog');
    const t = {
      app, db, origin, project, other, book, chapter, otherChapter, alpha, beta, art, noteService, log, dialog, hostPath,
      editor: dialog.locator('#content-editor .cm-content[contenteditable="true"]'),
      toolbar: dialog.getByRole('toolbar', { name: 'Markdown formatting' }),
      tool: (name) => dialog.getByRole('toolbar', { name: 'Markdown formatting' }).getByRole('button', { name, exact: true }),
      title: dialog.locator('[name="title"]'),
      save: dialog.getByRole('button', { name: 'Save', exact: true }),
      close: dialog.getByRole('button', { name: 'Close Edit Page' }),
      summary: dialog.locator('[data-dialog-error]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      feedback: page.locator('[data-dialog-feedback]'),
      edit: (note) => page.locator(`[data-project-related-note-edit="${note.id}"]`),
      card: (note) => page.locator(`[data-project-related-note="${note.id}"]`),
      projectInput: (id) => dialog.locator(`#note-projects-form input[value="${id}"]`),
      assetInput: (id) => dialog.locator(`#note-assets-form input[value="${id}"]`),
      region: page.locator('[data-project-related-notes-region]'),
      section: page.locator('[data-project-related-notes]'),
      noteTitle: (note) => page.locator(`[data-project-related-note="${note.id}"] .project-related-note-title`),
      disclosure: (note) => page.locator(`[data-project-related-note-disclosure="${note.id}"]`),
      pin: (note) => page.locator(`[data-project-related-note-pin="${note.id}"]`),
      refreshNote: page.locator('[data-project-related-notes-refresh-note]'),
      retry: page.locator('[data-project-related-notes-refresh-retry]'),
      markdown: () => dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      saved: (note) => noteService.getNote(note.id),
      committed: () => page.evaluate(() => window.__committed),
      visit: async () => {
        visited = false;
        await page.goto(origin + hostPath);
        await expect(page.locator('[data-project-related-note-editor][data-project-related-note-editor-bound="true"]')).toBeAttached();
        log.navigations.length = 0;
        visited = true;
        await page.evaluate((type) => {
          window.__projectDetailDocument = true;
          window.__committed = [];
          document.addEventListener(type, (event) => {
            window.__committed.push({
              kind: event.detail.kind,
              noteId: event.detail.noteId,
              dialogOpen: event.target.open,
              title: event.detail.payload?.values?.title ?? null,
            });
          });
        }, COMMITTED);
      },
      kept: async () => {
        expect(log.navigations).toEqual([]);
        expect(await page.evaluate(() => window.__projectDetailDocument === true)).toBe(true);
        expect(new URL(page.url()).pathname).toBe(hostPath);
      },
      open: async (note) => {
        await t.edit(note).click();
        await expect(dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
        await expect(dialog.locator('#note-form')).toHaveAttribute('action', `/notes/${note.id}`);
      },
      type: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+End');
        await page.keyboard.type(text);
      },
    };
    await run(t);
    expect(errors).toEqual([]);
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

// Holds the next matching request until release() says how to answer it.
async function hold(page, pathname, method) {
  let release;
  const released = new Promise((resolve) => { release = resolve; });
  let reached;
  const arrived = new Promise((resolve) => { reached = resolve; });
  let held = false;
  await page.route((url) => url.pathname === pathname, async (route) => {
    if (route.request().method() !== method || held) {
      await route.fallback();
      return;
    }
    held = true;
    reached();
    await (await released)(route);
  });
  return { arrived, release: (answer = (route) => route.fallback()) => release(answer) };
}

test('Edit opens the Page’s own dialog in place, fully enhanced, one at a time, for each note', async ({ page }) => {
  // Net document click/mousedown listeners: the editor's own come and go with it.
  // Net document pointerup/pointercancel listeners: the dialog's backdrop
  // tracking holds them only during a press, so replaced dialogs leave none.
  await page.addInitScript(() => {
    window.__documentListeners = 0;
    const add = EventTarget.prototype.addEventListener;
    const remove = EventTarget.prototype.removeEventListener;
    const types = new Set(['click', 'mousedown', 'pointerup', 'pointercancel']);
    const counted = (target, type) => target === document && types.has(type);
    EventTarget.prototype.addEventListener = function patchedAdd(type, ...rest) {
      if (counted(this, type)) window.__documentListeners += 1;
      return add.call(this, type, ...rest);
    };
    EventTarget.prototype.removeEventListener = function patchedRemove(type, ...rest) {
      if (counted(this, type)) window.__documentListeners -= 1;
      return remove.call(this, type, ...rest);
    };
  });
  await withProject(page, async (t) => {
    await t.visit();
    await expect(t.dialog).toHaveCount(0);
    await expect(t.edit(t.alpha)).toHaveAttribute('type', 'button');
    await expect(t.edit(t.alpha)).toHaveAccessibleName('Edit Alpha Page');

    // Keyboard: the control is a native button.
    await t.edit(t.alpha).focus();
    await page.keyboard.press('Enter');
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeVisible();
    await t.kept();
    expect(await t.dialog.evaluate((node) => node.matches(':modal'))).toBe(true);
    await expect(t.dialog).toHaveAccessibleName('Edit Page');
    expect(await t.dialog.evaluate((node) => node.contains(document.activeElement))).toBe(true);
    await expect(t.title).toHaveValue('Alpha Page');
    await expect(t.editor).toContainText('Alpha body');
    await expect(t.projectInput(t.project.id)).toBeChecked();
    expect(t.log.gets).toEqual([`/notes/${t.alpha.id}`]);

    // The same enhancers bound it as on Page Detail.
    const bound = () => t.dialog.evaluate((node) => [...new Set([node, ...node.querySelectorAll('*')]
      .flatMap((element) => Object.keys(element.dataset).filter((key) => key.endsWith('Bound'))))].sort());
    const projectBound = await bound();
    const listeners = () => page.evaluate(() => window.__documentListeners);
    const withOneEditor = await listeners();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();

    // A change made elsewhere is what the next Edit shows.
    t.noteService.updateNote(t.beta.id, { title: 'Beta Renamed', content: 'Beta changed', projectIds: [t.project.id] });
    await t.open(t.beta);
    await expect(t.title).toHaveValue('Beta Renamed');
    await expect(t.editor).toContainText('Beta changed');
    await expect(page.locator('[data-app-dialog]#note-edit-dialog')).toHaveCount(1);
    await expect(page.locator('#note-form')).toHaveCount(1);
    await expect(page.locator('[data-notes-editor-host] .cm-editor')).toHaveCount(1);
    await expect(page.locator('.notes-cm-toolbar')).toHaveCount(1);
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.beta)).toBeFocused();

    // Back to Alpha: nothing of Beta's carries over, and reopening works again.
    await t.open(t.alpha);
    await expect(t.title).toHaveValue('Alpha Page');
    await expect(t.editor).not.toContainText('Beta');
    await t.close.click();
    await t.open(t.alpha);
    await expect(t.title).toHaveValue('Alpha Page');
    // A replaced dialog still dismisses from a genuine backdrop press, once.
    const frame = await t.dialog.boundingBox();
    await page.mouse.click(Math.max(2, frame.x / 2), Math.max(2, frame.y / 2));
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();
    expect(await t.confirmation.evaluate((node) => node.open)).toBe(false);
    expect(t.log.gets).toEqual([`/notes/${t.alpha.id}`, `/notes/${t.beta.id}`, `/notes/${t.alpha.id}`, `/notes/${t.alpha.id}`]);
    await t.kept();
    // Each replaced editor released its document listeners once its last toolbar update ran.
    await expect.poll(listeners, { timeout: 5000 }).toBe(withOneEditor);

    await page.goto(`${t.origin}/notes/${t.alpha.id}`);
    await page.locator('.page-heading [data-dialog-open="note-edit-dialog"]').click();
    // Page Detail's own Notes dialog is the same Edit Page with the same one
    // editor (WP04A-1 moved it to CodeMirror; WP04B removed Toast UI): one
    // CodeMirror source editor under its toolbar, holding this Page's body,
    // and no other editor anywhere in the dialog.
    await expect(t.editor).toBeVisible();
    await expect(t.editor).toContainText('Alpha body');
    await expect(t.dialog.locator('[data-notes-editor-host] .cm-editor')).toHaveCount(1);
    await expect(t.dialog.locator('.notes-cm-toolbar')).toHaveCount(1);
    await expect(t.dialog.locator('[class*="toastui"], .ProseMirror')).toHaveCount(0);
    expect(await bound()).toEqual(projectBound);
  });
});

test('Save uses the Notes save once, reaches the server, and announces only a confirmed save', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const documentTitle = await page.title();
    await t.open(t.alpha);
    await t.title.fill('Alpha Edited');
    await t.editor.click();
    await page.keyboard.press('Control+A');
    await page.keyboard.type('Plain then bold words');
    for (let i = 0; i < 'bold words'.length; i += 1) await page.keyboard.press('Shift+ArrowLeft');
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe('Plain then **bold words**');
    await t.dialog.locator('#note-projects-form summary').click();
    await t.projectInput(t.other.id).check();
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeVisible();

    // A refusal keeps the draft, says why, and announces nothing.
    await t.title.fill('');
    await t.save.click();
    await expect(t.dialog.locator('#note-edit-title-error')).toHaveText('Title is required.');
    await expect(t.title).toBeFocused();
    await expect(t.editor).toContainText('Plain then **bold words**');
    await expect(t.projectInput(t.other.id)).toBeChecked();
    expect(await t.committed()).toEqual([]);

    // A lost answer is unconfirmed: the draft stays, nothing is announced or resent.
    await t.title.fill('Alpha Edited');
    await page.route(`**/notes/${t.alpha.id}`, (route) => (route.request().method() === 'POST'
      ? route.abort('connectionreset') : route.fallback()), { times: 1 });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved. Your draft is kept here');
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Alpha Edited');
    expect(await t.committed()).toEqual([]);
    expect(t.saved(t.alpha).title).toBe('Alpha Page');

    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.feedback).toContainText('Page “Alpha Edited” saved.');
    await expect(t.edit(t.alpha)).toBeFocused();
    expect(t.log.posts).toHaveLength(3);
    expect(t.log.posts[2].postData()).toContain('Plain+then+**bold+words**');
    expect(t.saved(t.alpha)).toMatchObject({
      title: 'Alpha Edited', content: 'Plain then **bold words**', projectIds: [t.project.id, t.other.id],
    });
    expect(await t.committed()).toEqual([
      { kind: 'saved', noteId: String(t.alpha.id), dialogOpen: false, title: 'Alpha Edited' },
    ]);
    // The Notes Page host code leaves Project Detail's title; WP5 refreshes the cards.
    await expect(page).toHaveTitle(documentTitle);
    await expect(t.card(t.alpha).locator('.project-related-note-title')).toHaveText('Alpha Edited');
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await t.kept();

    // Reopened: the saved values, with nothing unsaved to ask about.
    await t.open(t.alpha);
    await expect(t.title).toHaveValue('Alpha Edited');
    await expect(t.editor).toContainText('Plain then **bold words**');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    expect(t.log.posts).toHaveLength(3);
  });
});

test('Markdown source content reaches the server', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.beta);
    await t.editor.click();
    await page.keyboard.press('Control+A');
    await page.keyboard.insertText('# Fresh heading\n\n- one');
    expect(await t.markdown()).toBe('# Fresh heading\n\n- one');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.beta).content).toBe('# Fresh heading\n\n- one');
    await t.kept();
  });
});

test('the unsaved-changes guard and a pending save keep the dialog, and its draft', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await t.type(' draft');

    // As on Page Detail, Escape from a field (the editor surface keeps its own).
    await t.title.focus();
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toContainText('Alpha body draft');

    const post = await hold(page, `/notes/${t.alpha.id}`, 'POST');
    await t.save.click();
    await post.arrived;
    await page.keyboard.press('Escape');
    await t.close.click({ force: true });
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    // Nothing behind the modal dialog can start another Edit.
    expect(await t.edit(t.beta).evaluate((node) => document.elementFromPoint(
      node.getBoundingClientRect().x + 2, node.getBoundingClientRect().y + 2,
    ) === node)).toBe(false);
    post.release();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha).content).toBe('Alpha body draft');

    // Discard restores the saved values for the next open.
    await t.open(t.alpha);
    await t.type(' throwaway');
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();
    await t.open(t.alpha);
    await expect(t.editor).toContainText('Alpha body draft');
    await expect(t.editor).not.toContainText('throwaway');
    expect(t.log.posts).toHaveLength(1);
  });
});

test('rapid Edits install only the newest note, and a load that lost its card or turn mounts nothing', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    // Alpha's answer comes after Beta's.
    const alphaGet = await hold(page, `/notes/${t.alpha.id}`, 'GET');
    await t.edit(t.alpha).click();
    await alphaGet.arrived;
    await expect(t.edit(t.alpha)).toHaveAttribute('aria-busy', 'true');
    await t.edit(t.beta).click();
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Beta Page');
    await expect(t.edit(t.alpha)).not.toHaveAttribute('aria-busy', 'true');
    alphaGet.release((route) => route.fallback().catch(() => {}));
    await page.waitForTimeout(300);
    await expect(t.title).toHaveValue('Beta Page');
    await expect(page.locator('#note-edit-dialog')).toHaveCount(1);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await page.unrouteAll({ behavior: 'wait' });

    // Pressing the same Edit twice reads once.
    t.log.gets.length = 0;
    await t.edit(t.alpha).dblclick();
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Alpha Page');
    expect(t.log.gets).toEqual([`/notes/${t.alpha.id}`]);
    await t.close.click();

    // The card goes away while its editor loads.
    const gone = await hold(page, `/notes/${t.beta.id}`, 'GET');
    await t.edit(t.beta).click();
    await gone.arrived;
    await t.card(t.beta).evaluate((card) => card.closest('li').remove());
    gone.release((route) => route.fallback().catch(() => {}));
    await page.waitForTimeout(300);
    await expect(t.dialog).toBeHidden();
    await expect(page.locator('#note-form')).toHaveAttribute('action', `/notes/${t.alpha.id}`);
    await t.kept();
  });
});

test('a failed load leaves Project Detail usable with a message, and Edit can try again', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const path = `**/notes/${t.alpha.id}`;
    const failures = [
      (route) => route.abort('failed'),
      (route) => route.fulfill({ status: 500, contentType: 'text/html', body: '<html><body>Error</body></html>' }),
      (route) => route.fulfill({ status: 200, contentType: 'application/json', body: '{}' }),
      // A page without this Page's dialog (a sign-in page, say).
      (route) => route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><dialog id="note-edit-dialog" data-app-dialog><form id="note-form" action="/notes/999"></form></dialog>' }),
    ];
    for (const failure of failures) {
      await page.route(path, failure, { times: 1 });
      await t.edit(t.alpha).click();
      await expect(t.feedback).toContainText('The Page editor could not be opened. Try again.');
      await expect(t.feedback).toHaveClass(/notice--error/);
      await expect(t.feedback).toHaveAttribute('role', 'status');
      await expect(page.locator('#note-edit-dialog')).toHaveCount(0);
      await expect(t.edit(t.alpha)).not.toHaveAttribute('aria-busy', 'true');
      await expect(t.edit(t.alpha)).toBeFocused();
    }
    // Pin and disclosure still work.
    await t.card(t.alpha).locator('[data-project-related-note-disclosure]').click();
    await expect(t.card(t.alpha).locator('[data-project-related-note-preview]')).toBeVisible();
    await t.card(t.alpha).locator('[data-project-related-note-pin]').click();
    await expect(t.card(t.alpha).locator('[data-project-related-note-pin]')).toHaveAttribute('aria-pressed', 'true');

    await t.open(t.alpha);
    await t.close.click();

    // A Page deleted elsewhere is reported as gone.
    t.noteService.deleteNote(t.beta.id);
    await t.edit(t.beta).click();
    await expect(t.feedback).toContainText('This Page is no longer available.');
    await expect(page.locator('#note-edit-dialog')).toHaveAttribute('aria-labelledby', 'note-edit-dialog-title');
    await expect(page.locator('#note-form')).toHaveAttribute('action', `/notes/${t.alpha.id}`);
    await t.kept();
  });
});

test('Move stays on Project Detail and is announced; Delete goes to the parent with Undo', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await t.type(' draft');
    await t.dialog.locator('#note-move-target').evaluate((select, value) => { select.value = value; }, `chapter:${t.otherChapter.id}`);
    await t.dialog.locator('summary', { hasText: 'Move Page' }).click();
    await t.dialog.locator('button[form="note-move-form"]').click();
    const notice = t.dialog.locator('[data-dialog-move-notice]');
    await expect(notice).toContainText('Your unsaved edits are still here.');
    await expect(t.dialog).toBeVisible();
    expect(t.saved(t.alpha)).toMatchObject({ chapter_id: t.otherChapter.id, content: 'Alpha body' });
    expect(await t.committed()).toEqual([
      { kind: 'moved', noteId: String(t.alpha.id), dialogOpen: true, title: null },
    ]);
    // The read after the move adopted its saved location without any Notes Page markup.
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await expect(t.dialog.locator('#note-move-target')).toHaveValue(`chapter:${t.otherChapter.id}`);
    await expect(t.editor).toContainText('Alpha body draft');
    await t.kept();

    // The draft is still guarded, and Save lands on the moved Page.
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha)).toMatchObject({ chapter_id: t.otherChapter.id, content: 'Alpha body draft' });
    await t.kept();

    // Delete keeps its confirmation, then leaves for the Page's parent with Undo.
    await t.open(t.beta);
    await t.dialog.locator('summary', { hasText: 'Delete Page' }).click();
    const remove = t.dialog.locator('button[form="note-delete-form"]');
    await remove.click();
    await expect(t.confirmation).toContainText('Delete Page?');
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.dialog).toBeVisible();
    expect(t.saved(t.beta)).toBeTruthy();
    await remove.click();
    await t.confirmation.getByRole('button', { name: 'Delete Page' }).click();
    await expect(page).toHaveURL(new RegExp(`/notes/chapters/${t.chapter.id}$`));
    await expect(page.locator('[data-page-deletion-undo-alert]')).toContainText('Page “Beta Page” deleted.');
  });
});

// WP4-F2 (P2): a press tracked on the dialog adds document pointerup/pointercancel
// listeners. A dialog closed (Escape) while the press is held must drop them at
// closure, so a press released later and the dialog's replacement leave none.
// The mounted CodeMirror editor holds its own pair of document capture
// listeners (UX-WP01-F6-F6 pointer ownership) for as long as it is mounted:
// they are told apart by owner, handler identity and capture mode, must never
// accumulate, and must go when the editor is replaced.
test('a dialog closed mid-press drops its backdrop pointer listeners; the editor’s own go with the editor', async ({ page }) => {
  await page.addInitScript(() => {
    // Every live document pointerup/pointercancel listener, keyed as the
    // browser keys them (type, handler, capture), with the module that added it.
    const live = new Map();
    const removed = [];
    const handlerIds = new WeakMap();
    let nextId = 1;
    const idOf = (handler) => {
      if (!handlerIds.has(handler)) handlerIds.set(handler, nextId++);
      return handlerIds.get(handler);
    };
    const captureOf = (options) => (typeof options === 'boolean' ? options : Boolean(options?.capture));
    // The editor is its own module (served as a `notes-editor-codemirror`
    // chunk); the dialog's backdrop tracking listens in the bubble phase from
    // the page's main code. Anything else is neither.
    const ownerOf = (stack, capture) => {
      if (/notes-editor-codemirror[-.]/.test(stack)) return 'editor';
      return capture ? 'other' : 'backdrop';
    };
    const counted = (target, type) => target === document && (type === 'pointerup' || type === 'pointercancel');
    const keyOf = (type, handler, options) => `${type}|${idOf(handler)}|${captureOf(options)}`;
    const add = EventTarget.prototype.addEventListener;
    const remove = EventTarget.prototype.removeEventListener;
    EventTarget.prototype.addEventListener = function patchedAdd(type, handler, options) {
      if (counted(this, type) && handler) {
        const key = keyOf(type, handler, options);
        // The browser ignores a second identical registration; so does this.
        if (!live.has(key)) {
          live.set(key, { type, id: idOf(handler), capture: captureOf(options), owner: ownerOf(new Error().stack || '', captureOf(options)) });
        }
      }
      return add.call(this, type, handler, options);
    };
    EventTarget.prototype.removeEventListener = function patchedRemove(type, handler, options) {
      if (counted(this, type) && handler) {
        const key = keyOf(type, handler, options);
        if (live.has(key)) {
          removed.push(live.get(key).id);
          live.delete(key);
        }
      }
      return remove.call(this, type, handler, options);
    };
    window.__pointerListeners = () => ({ live: [...live.values()], removed: [...removed] });
  });
  await withProject(page, async (t) => {
    await t.visit();
    const snapshot = () => page.evaluate(() => window.__pointerListeners());
    const owned = async (owner) => (await snapshot()).live.filter((entry) => entry.owner === owner)
      .sort((a, b) => a.type.localeCompare(b.type));
    const shape = (entries) => entries.map(({ type, capture }) => `${type}:${capture ? 'capture' : 'bubble'}`);
    const ids = (entries) => entries.map((entry) => entry.id).sort((a, b) => a - b);
    const allRemoved = async (list) => {
      const { removed } = await snapshot();
      return list.every((id) => removed.includes(id));
    };
    const EDITOR_PAIR = ['pointercancel:capture', 'pointerup:capture'];
    const BACKDROP_PAIR = ['pointercancel:bubble', 'pointerup:bubble'];
    // Listeners no dialog or editor added stay exactly as they were.
    const others = async () => (await snapshot()).live.filter((entry) => entry.owner === 'other');
    const baseline = await others();
    expect(await owned('backdrop')).toEqual([]);
    expect(await owned('editor')).toEqual([]);

    // The backdrop pair exists only while a press is tracked: added on the
    // press, removed by Escape's closure, nothing left by the later release.
    // The editor's capture pair stays exactly one pair, its own, while that
    // editor is mounted; the replaced editor's pair is removed.
    let previousEditor = null;
    for (const note of [t.alpha, t.beta, t.alpha]) {
      await t.open(note);
      if (previousEditor) {
        // The replaced editor is destroyed shortly after its dialog is unmounted.
        await expect.poll(() => allRemoved(previousEditor)).toBe(true);
      }
      const editor = await owned('editor');
      expect(shape(editor)).toEqual(EDITOR_PAIR);
      const editorIds = ids(editor);
      if (previousEditor) expect(editorIds.some((id) => previousEditor.includes(id))).toBe(false);
      expect(await owned('backdrop')).toEqual([]);

      const field = await t.title.boundingBox();
      await page.mouse.move(field.x + 5, field.y + 5);
      await page.mouse.down();
      const pressed = await owned('backdrop');
      expect(shape(pressed)).toEqual(BACKDROP_PAIR);
      const backdropIds = ids(pressed);
      expect(ids(await owned('editor'))).toEqual(editorIds);

      await page.keyboard.press('Escape');
      await expect(t.dialog).toBeHidden();
      expect(await owned('backdrop')).toEqual([]);
      expect(await allRemoved(backdropIds)).toBe(true);
      // The closed dialog's editor is still mounted: its own pair, unchanged.
      expect(ids(await owned('editor'))).toEqual(editorIds);

      await page.mouse.up();
      expect(await owned('backdrop')).toEqual([]);
      expect(ids(await owned('editor'))).toEqual(editorIds);
      previousEditor = editorIds;
    }
    await t.open(t.beta);
    await expect(page.locator('#note-edit-dialog')).toHaveCount(1);
    await expect.poll(() => allRemoved(previousEditor)).toBe(true);
    expect(shape(await owned('editor'))).toEqual(EDITOR_PAIR);
    expect(await owned('backdrop')).toEqual([]);
    const currentEditor = ids(await owned('editor'));
    const editorKept = async () => expect(ids(await owned('editor'))).toEqual(currentEditor);

    // A cancelled press drops them and dismisses nothing.
    await t.dialog.evaluate((dialog) => {
      dialog.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 7 }));
    });
    expect(shape(await owned('backdrop'))).toEqual(BACKDROP_PAIR);
    await page.evaluate(() => document.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true, pointerId: 7 })));
    expect(await owned('backdrop')).toEqual([]);
    await editorKept();
    await t.dialog.evaluate((dialog) => dialog.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    await expect(t.dialog).toBeVisible();

    // Another pointer's release leaves the tracked press alone.
    await t.dialog.evaluate((dialog) => {
      dialog.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 8 }));
      document.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 9 }));
    });
    expect(shape(await owned('backdrop'))).toEqual(BACKDROP_PAIR);
    await page.evaluate(() => document.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 8 })));
    expect(await owned('backdrop')).toEqual([]);
    await editorKept();

    // A genuine backdrop press still dismisses, and leaves no backdrop pair.
    const frame = await t.dialog.boundingBox();
    await page.mouse.click(Math.max(2, frame.x / 2), Math.max(2, frame.y / 2));
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.beta)).toBeFocused();
    expect(await owned('backdrop')).toEqual([]);
    await editorKept();
    expect(await others()).toEqual(baseline);
    await t.kept();
  });
});

// WP4-F2 (P3): Alpha's post-save read answers after Beta's dialog replaced it.
// The detached dialog is still a Project Detail editor: its answer adopts only
// its own state, reports no failure, and leaves Beta and the page alone.
test('a saved Page’s late read after its dialog was replaced reports nothing and touches nothing else', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const heading = await page.locator('h1').first().textContent();
    const documentTitle = await page.title();
    await t.open(t.alpha);
    await t.title.fill('Alpha Edited');
    const read = await hold(page, `/notes/${t.alpha.id}`, 'GET');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await read.arrived;
    await expect(t.feedback).toContainText('Page “Alpha Edited” saved.');

    await t.open(t.beta);
    await t.title.fill('Beta Draft');
    let answered;
    const status = new Promise((resolve) => { answered = resolve; });
    read.release(async (route) => {
      const response = await route.fetch();
      answered(response.status());
      await route.fulfill({ response });
    });
    expect(await status).toBe(200);
    await page.waitForTimeout(300);

    await expect(t.feedback).not.toContainText('could not be read again');
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await expect(page.locator('[data-chapter-refresh-retry]')).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    await expect(page.locator('#note-form')).toHaveAttribute('action', `/notes/${t.beta.id}`);
    await expect(t.title).toHaveValue('Beta Draft');
    await t.type(' still editable');
    expect(await t.markdown()).toContain('still editable');
    expect(await page.locator('h1').first().textContent()).toBe(heading);
    await expect(page).toHaveTitle(documentTitle);
    expect(await t.committed()).toEqual([
      { kind: 'saved', noteId: String(t.alpha.id), dialogOpen: false, title: 'Alpha Edited' },
    ]);
    expect(t.saved(t.alpha).title).toBe('Alpha Edited');
    await t.kept();
  });
});

test('a current Project Detail editor’s failed read after a save still reports it, with Retry', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await t.title.fill('Alpha Edited');
    let failed = false;
    await page.route(`**/notes/${t.alpha.id}`, (route) => {
      if (route.request().method() !== 'GET' || failed) return route.fallback();
      failed = true;
      return route.fulfill({ status: 500, contentType: 'text/html', body: 'Error' });
    });
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.feedback).toContainText('The Page was saved, but its saved version could not be read again.');
    const retry = page.locator('[data-chapter-refresh-retry]');
    await expect(retry).toHaveCount(1);
    await retry.click();
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await expect(retry).toHaveCount(0);
    expect(await t.committed()).toEqual([
      { kind: 'saved', noteId: String(t.alpha.id), dialogOpen: false, title: 'Alpha Edited' },
    ]);
    await t.open(t.alpha);
    await expect(t.title).toHaveValue('Alpha Edited');
    await t.kept();
  });
});

// ─── WP5: Related Notes refresh in place ───────────────────────────────────
// A confirmed save or Move (the commit event above) runs the Project Detail
// refresh (one GET of the page), whose "related-notes" region replaces the
// cards. Expansion is kept for surviving notes, pins are only read, a failed
// refresh keeps the cards with a GET-only Retry, and older answers never win.

// Assets are offered for the selected projects; a saved asset whose project is
// dropped stays as a retained asset.
async function setAssociations(t, page, { project, asset }) {
  if (asset !== undefined) {
    const offered = t.dialog.locator('#note-assets-form summary');
    if (await offered.isVisible()) {
      await offered.click();
      await t.assetInput(t.art.id).setChecked(asset);
      await page.keyboard.press('Escape');
    } else {
      await t.dialog.locator(`[data-note-retained-options] input[value="${t.art.id}"]`).setChecked(asset);
    }
  }
  if (project !== undefined) {
    await t.dialog.locator('#note-projects-form summary').click();
    await t.projectInput(t.project.id).setChecked(project);
    await page.keyboard.press('Escape');
  }
  await expect(t.dialog).toBeVisible();
}

test('a confirmed save refreshes Related Notes in place with one GET, keeping scroll and focus', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 420 });
  await withProject(page, async (t) => {
    await t.visit();
    await t.edit(t.alpha).scrollIntoViewIfNeeded();
    const before = await t.card(t.alpha).elementHandle();
    await t.open(t.alpha);
    await t.title.fill('Alpha Renamed');
    await t.editor.click();
    await page.keyboard.press('Control+A');
    await page.keyboard.type('Fresh preview words');
    // The refresh waits until the save's own notice is on show, so what the
    // refresh does to scroll is measured alone.
    const refresh = await hold(page, t.hostPath, 'GET');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await refresh.arrived;
    await expect(t.feedback).toContainText('Page “Alpha Renamed” saved.');
    await page.evaluate(() => window.scrollBy(0, 40));
    const scrollY = await page.evaluate(() => window.scrollY);
    expect(scrollY).toBeGreaterThan(0);
    refresh.release();

    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Renamed');
    await expect(t.edit(t.alpha)).toHaveAccessibleName('Edit Alpha Renamed');
    await expect(t.edit(t.alpha)).toBeFocused();
    expect(await before.evaluate((card) => card.isConnected)).toBe(false);
    expect(Math.abs(await page.evaluate(() => window.scrollY) - scrollY)).toBeLessThanOrEqual(2);
    await t.disclosure(t.alpha).click();
    await expect(page.locator(`[data-project-related-note-preview="${t.alpha.id}"]`)).toContainText('Fresh preview words');
    await expect(t.feedback).toContainText('Page “Alpha Renamed” saved.');
    await expect(t.refreshNote).toHaveCount(0);
    await expect(t.section).toHaveCount(1);
    await expect(page.locator('[data-project-related-note]')).toHaveCount(2);
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET']);
    await t.kept();
  });
});

test('association changes reconcile membership; the last note leaves the empty section; a Project Edit refresh repopulates', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();

    // Beta loses its only association: its card goes, focus to the section heading.
    await t.open(t.beta);
    await setAssociations(t, page, { project: false });
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.card(t.beta)).toHaveCount(0);
    await expect(page.locator('[data-project-related-note]')).toHaveCount(1);
    await expect(page.locator('#project-related-notes-heading')).toBeFocused();

    // Alpha gains one of the project's assets, then drops its project link.
    await t.open(t.alpha);
    await setAssociations(t, page, { asset: true });
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    // WP6.1: no association badges; the linked asset preview shows membership.
    await expect(t.card(t.alpha).locator('[data-project-related-note-association]')).toHaveCount(0);
    await expect(t.card(t.alpha).locator(`[data-project-related-note-asset="${t.art.id}"]`)).toHaveCount(1);
    await t.open(t.alpha);
    await setAssociations(t, page, { project: false });
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.card(t.alpha).locator('[data-project-related-note-association]')).toHaveCount(0);
    await expect(t.card(t.alpha).locator(`[data-project-related-note-asset="${t.art.id}"]`)).toHaveCount(1);
    await expect(page.locator('[data-project-related-note]')).toHaveCount(1);
    await expect(t.edit(t.alpha)).toBeFocused();

    // The last qualifying note goes (WP6.5): the section stays, with its
    // heading, Create new note and empty state; focus goes to its heading.
    await t.open(t.alpha);
    await setAssociations(t, page, { asset: false });
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.section).toHaveCount(1);
    await expect(t.region).toHaveCount(1);
    await expect(page.locator('[data-project-related-note]')).toHaveCount(0);
    await expect(t.section.locator('#project-related-notes-heading')).toHaveText('Related Notes');
    await expect(t.section.locator('[data-project-related-notes-empty]')).toHaveText('No related notes yet.');
    await expect(t.section.getByRole('button', { name: 'Create new note' })).toBeVisible();
    await expect(page.locator('.project-detail-releases h2')).toHaveText('Releases');
    await expect(page.locator('#project-related-notes-heading')).toBeFocused();
    expect(t.log.posts).toHaveLength(4);

    // Empty -> populated through the existing Project Edit refresh, together
    // with the project regions it already replaces (one GET).
    t.noteService.updateNote(t.beta.id, { title: 'Beta Back', content: 'Beta body', projectIds: [t.project.id] });
    await page.locator('.project-detail-action-toolbar [data-project-edit-id]').click();
    const projectDialog = page.locator('#project-edit-dialog');
    await expect(projectDialog.locator('button[data-dialog-submit]')).toBeEnabled();
    await projectDialog.locator('#title').fill('Host Project Renamed');
    expect(t.log.refreshes).toHaveLength(4);
    const opened = t.log.refreshes.length;
    await projectDialog.locator('button[data-dialog-submit]').click();
    await expect(projectDialog).toBeHidden();
    await expect(t.feedback).toHaveText('Project updated.');
    await expect(page.locator('.app-section-title')).toContainText('Host Project Renamed');
    await expect(t.section).toHaveCount(1);
    await expect(t.section.locator('[data-project-related-notes-empty]')).toHaveCount(0);
    await expect(page.locator('#project-related-notes-heading')).toHaveCount(1);
    await expect(t.noteTitle(t.beta)).toHaveText('Beta Back');
    await expect(t.card(t.beta)).toHaveAttribute('data-project-related-note-bound', 'true');
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'false');
    await t.disclosure(t.beta).click();
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'true');
    await expect(t.region).toHaveCount(1);
    // Four note refreshes, then the Project Edit save and its one refresh.
    expect(t.log.refreshes.slice(opened)).toEqual(['POST', 'GET']);
    await t.kept();
  });
});

test('a refresh keeps manual expansion and pins, and new notes start from their own pin', async ({ page }) => {
  await withProject(page, async (t) => {
    const key = (note) => `creatorcrate:related-notes:v1:note:${note.id}`;
    const gamma = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Gamma Page', content: 'Gamma body' });
    const delta = t.noteService.createNote({
      chapterId: t.chapter.id,
      title: 'Delta Page',
      content: ['Delta body', ...Array.from({ length: 25 }, (_, i) => `Delta paragraph ${i}`), '```\ncopy me\n```', 'Delta final line.'].join('\n\n'),
    });
    await t.visit();
    await page.evaluate(([alpha, gammaKey]) => {
      localStorage.setItem(alpha, '1');
      localStorage.setItem(gammaKey, '1');
    }, [key(t.alpha), key(gamma)]);
    await t.visit();
    await expect(t.disclosure(t.alpha)).toHaveAttribute('aria-expanded', 'true');
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'false');
    // Pinned Alpha collapsed by hand; unpinned Beta expanded by hand.
    await t.disclosure(t.alpha).click();
    await t.disclosure(t.beta).click();

    // Gamma (pinned) and Delta (unpinned) join while Beta is edited.
    for (const note of [gamma, delta]) {
      t.noteService.updateNote(note.id, { title: note.title, content: note.content, projectIds: [t.project.id] });
    }
    await t.open(t.beta);
    await t.title.fill('Beta Edited');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.noteTitle(t.beta)).toHaveText('Beta Edited');

    await expect(t.disclosure(t.alpha)).toHaveAttribute('aria-expanded', 'false');
    await expect(t.pin(t.alpha)).toHaveAttribute('aria-pressed', 'true');
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'true');
    await expect(t.pin(t.beta)).toHaveAttribute('aria-pressed', 'false');
    await expect(page.locator(`[data-project-related-note-preview="${t.beta.id}"]`)).toBeVisible();
    await expect(t.disclosure(gamma)).toHaveAttribute('aria-expanded', 'true');
    await expect(t.disclosure(delta)).toHaveAttribute('aria-expanded', 'false');
    // WP6.1: refreshed cards keep the corrected presentation: the visible
    // Show/Hide note text follows each card's restored expansion, the icon
    // controls keep their names and tooltips, and the whole Page is there
    // with its code block enhanced.
    const label = (note) => t.disclosure(note).locator('[data-project-related-note-disclosure-label]');
    await expect(label(t.alpha)).toHaveText('Show note');
    await expect(label(t.beta)).toHaveText('Hide note');
    await expect(label(gamma)).toHaveText('Hide note');
    await expect(label(delta)).toHaveText('Show note');
    await expect(t.pin(gamma)).toHaveAttribute('data-tooltip', 'Unpin note');
    await expect(t.pin(gamma)).toHaveAccessibleName('Unpin Gamma Page');
    await expect(t.edit(t.beta)).toHaveAccessibleName('Edit Beta Edited');
    await expect(t.edit(t.beta)).toHaveAttribute('data-tooltip', 'Edit note');
    await expect(page.locator('[data-project-related-note-association]')).toHaveCount(0);
    const deltaPreview = page.locator(`[data-project-related-note-preview="${delta.id}"]`);
    await expect(deltaPreview.locator('p').filter({ hasText: 'Delta final line.' })).toHaveCount(1);
    await expect(deltaPreview.locator('pre.notes-code-block-enhanced .notes-code-copy')).toHaveCount(1);
    expect(await page.evaluate((keys) => keys.map((k) => localStorage.getItem(k)),
      [key(t.alpha), key(t.beta), key(gamma), key(delta)])).toEqual(['1', null, '1', null]);

    // Each replaced card is bound once: one click toggles once, Pin still works.
    await t.disclosure(t.beta).click();
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'false');
    await expect(label(t.beta)).toHaveText('Show note');
    await t.disclosure(t.beta).click();
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'true');
    await expect(label(t.beta)).toHaveText('Hide note');
    await t.pin(delta).click();
    await expect(t.pin(delta)).toHaveAttribute('aria-pressed', 'true');
    await expect(t.disclosure(delta)).toHaveAttribute('aria-expanded', 'true');
    await expect(label(delta)).toHaveText('Hide note');
    await expect(deltaPreview).toBeVisible();
    await expect(deltaPreview.locator('pre .notes-code-copy')).toHaveCount(1);
    expect(await page.evaluate((k) => localStorage.getItem(k), key(delta))).toBe('1');
    await expect(page.locator('[data-project-related-note]')).toHaveCount(4);
    await expect(page.locator('[data-project-related-note]:not([data-project-related-note-bound="true"])')).toHaveCount(0);
  });
});

test('a failed refresh after a save says the Page was saved, keeps the cards, and Retry only reads', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    let failNext = true;
    await page.route((url) => url.pathname === t.hostPath, async (route) => {
      if (failNext && route.request().method() === 'GET' && route.request().resourceType() === 'fetch') {
        failNext = false;
        await route.fulfill({ status: 500, contentType: 'text/html', body: '<p>broken</p>' });
        return;
      }
      await route.fallback();
    });
    await t.open(t.alpha);
    await t.title.fill('Alpha Saved');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.feedback).toContainText('Page “Alpha Saved” saved.');
    await expect(t.refreshNote).toHaveText('Related Notes could not be updated, so they may be out of date.');
    await expect(t.retry).toHaveText('Retry refresh');
    await expect(t.feedback).not.toContainText(/not saved|could not be saved/i);
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Page');
    expect(t.saved(t.alpha).title).toBe('Alpha Saved');

    // A page whose Notes read failed is not a refresh either: the cards stay.
    const service = t.noteService;
    const read = service.listRelatedNotesForProject;
    service.listRelatedNotesForProject = () => { throw new Error('SQLITE_BUSY'); };
    await t.retry.click();
    await expect.poll(() => t.log.refreshes.length).toBe(2);
    await expect(t.retry).toBeVisible();
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Page');
    await expect(page.locator('[data-project-related-notes-error]')).toHaveCount(0);
    service.listRelatedNotesForProject = read;

    // Retry from the keyboard recovers, and focus goes to the saved note's Edit.
    await t.retry.focus();
    await page.keyboard.press('Enter');
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Saved');
    await expect(t.refreshNote).toHaveCount(0);
    await expect(t.retry).toHaveCount(0);
    await expect(t.edit(t.alpha)).toBeFocused();
    await expect(t.feedback).toContainText('Page “Alpha Saved” saved.');
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET', 'GET', 'GET']);

    // The editor still works afterwards.
    await t.open(t.alpha);
    await expect(t.title).toHaveValue('Alpha Saved');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.kept();
  });
});

test('an older refresh answering late never overwrites a newer one, and an Edit during a refresh opens the same note', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const staleHtml = await (await page.request.get(t.origin + t.hostPath)).text();

    // Two confirmed saves close together; the first refresh answers last, stale.
    const first = await hold(page, t.hostPath, 'GET');
    await t.open(t.alpha);
    await t.title.fill('Alpha One');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await first.arrived;
    await t.open(t.beta);
    await t.title.fill('Beta Two');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.noteTitle(t.beta)).toHaveText('Beta Two');
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha One');
    first.release((route) => route.fulfill({ status: 200, contentType: 'text/html', body: staleHtml }).catch(() => {}));
    await page.waitForTimeout(300);
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha One');
    await expect(t.noteTitle(t.beta)).toHaveText('Beta Two');
    await expect(page.locator('[data-project-related-note]')).toHaveCount(2);
    await expect(t.refreshNote).toHaveCount(0);

    // Edit pressed while a refresh is replacing its card still opens that note.
    const refresh = await hold(page, t.hostPath, 'GET');
    await t.open(t.beta);
    await t.title.fill('Beta Three');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await refresh.arrived;
    const load = await hold(page, `/notes/${t.alpha.id}`, 'GET');
    await t.edit(t.alpha).click();
    await load.arrived;
    refresh.release();
    await expect(t.noteTitle(t.beta)).toHaveText('Beta Three');
    load.release();
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Alpha One');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();
    await expect(t.edit(t.alpha)).not.toHaveAttribute('aria-busy', 'true');
    expect(t.log.posts).toHaveLength(3);
    await t.kept();
  });
});

test('a confirmed Move refreshes Related Notes under the open editor, and closing returns focus to the note’s Edit', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    const oldEdit = await t.edit(t.alpha).elementHandle();
    await t.open(t.alpha);
    await t.dialog.locator('#note-move-target').evaluate((select, value) => { select.value = value; }, `chapter:${t.otherChapter.id}`);
    await t.dialog.locator('summary', { hasText: 'Move Page' }).click();
    await t.dialog.locator('button[form="note-move-form"]').click();
    await expect.poll(() => t.committed()).toEqual([
      { kind: 'moved', noteId: String(t.alpha.id), dialogOpen: true, title: null },
    ]);
    await expect.poll(() => t.log.refreshes).toEqual(['GET']);
    await expect.poll(() => oldEdit.evaluate((edit) => edit.isConnected)).toBe(false);
    // The open editor is untouched and keeps focus.
    await expect(t.dialog).toBeVisible();
    expect(await page.evaluate(() => document.getElementById('note-edit-dialog').contains(document.activeElement))).toBe(true);
    await expect(page.locator('#note-edit-dialog')).toHaveCount(1);
    expect(t.saved(t.alpha).chapter_id).toBe(t.otherChapter.id);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();
    expect(t.log.posts).toHaveLength(0);
    await t.kept();
  });
});

// ─── Milestone 2 F2: a committed save whose answer was lost ────────────────
// The POST reaches the server and commits, but its answer never arrives. The
// Notes binder keeps its draft and unconfirmed message and reads the Page
// (GET /notes/:id). When that read installs and holds exactly the draft sent,
// the dialog announces NOTE_EDIT_RECONCILED_EVENT (never the commit event),
// and Project Detail runs its GET-only Related Notes refresh.

const RECONCILED = 'creatorcrate:note-edit-reconciled';

async function watchReconciled(page) {
  await page.evaluate((type) => {
    window.__reconciled = [];
    document.addEventListener(type, (event) => window.__reconciled.push(String(event.detail.noteId)));
  }, RECONCILED);
}

// The next POST of this Page reaches the server, which commits it, and its
// answer is then dropped before the page receives it.
async function commitThenDrop(page, note) {
  let dropped = false;
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    if (route.request().method() !== 'POST' || dropped) return route.fallback();
    dropped = true;
    await route.fetch();
    return route.abort('connectionreset');
  });
}

async function draftReconciled(t, page) {
  await t.title.fill('Reconciled Title');
  await t.editor.click();
  await page.keyboard.press('Control+A');
  await page.keyboard.type('Reconciled body words');
}

test('F2: a committed save whose answer was lost refreshes Related Notes once its read shows the draft saved', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    // Beta expanded by hand, Alpha pinned: both survive the refresh.
    await t.disclosure(t.beta).click();
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'true');
    await t.pin(t.alpha).click();
    await expect(t.pin(t.alpha)).toHaveAttribute('aria-pressed', 'true');
    const pins = await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort()));

    await t.open(t.alpha);
    await draftReconciled(t, page);
    await commitThenDrop(page, t.alpha);
    await t.save.click();

    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect(t.noteTitle(t.alpha)).toHaveText('Reconciled Title');
    expect(t.saved(t.alpha)).toMatchObject({ title: 'Reconciled Title', content: 'Reconciled body words' });
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Reconciled Title');
    // The refresh never takes focus from the open dialog.
    expect(await page.evaluate(() => document.getElementById('note-edit-dialog').contains(document.activeElement))).toBe(true);
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET']);
    expect(await t.committed()).toEqual([]);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(t.alpha.id)]);
    await expect(t.refreshNote).toHaveCount(0);
    await expect(t.disclosure(t.beta)).toHaveAttribute('aria-expanded', 'true');
    await expect(t.pin(t.alpha)).toHaveAttribute('aria-pressed', 'true');
    expect(await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort()))).toBe(pins);

    // The draft is the saved version now: Close asks nothing, and focus goes
    // to the refreshed card's Edit.
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();
    await expect(page.locator(`[data-project-related-note-preview="${t.alpha.id}"]`)).toContainText('Reconciled body words');
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET']);
    expect(await page.evaluate(() => window.__reconciled)).toHaveLength(1);
    expect(await page.locator('#note-edit-dialog').count()).toBe(1);
    await t.kept();
  });
});

test('F2: a refusal, an unread outcome or a draft the server does not hold refreshes nothing', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);

    // A refusal wrote nothing: no read, no announcement.
    await t.title.fill('');
    await t.save.click();
    await expect(t.dialog.locator('#note-edit-title-error')).toHaveText('Title is required.');

    // Committed, answer lost, and the read after it fails: still unconfirmed.
    await draftReconciled(t, page);
    let failedRead = false;
    await page.route((url) => url.pathname === `/notes/${t.alpha.id}`, (route) => {
      if (route.request().method() !== 'GET' || failedRead) return route.fallback();
      failedRead = true;
      return route.fulfill({ status: 500, contentType: 'text/html', body: 'Error' });
    });
    await commitThenDrop(page, t.alpha);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect.poll(() => failedRead).toBe(true);
    await page.waitForTimeout(300);
    expect(t.saved(t.alpha).title).toBe('Reconciled Title');
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Page');
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Reconciled Title');
    await expect(t.editor).toContainText('Reconciled body words');
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await expect(t.refreshNote).toHaveCount(0);
    expect(t.log.refreshes).toEqual([]);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    expect(await t.committed()).toEqual([]);

    // Lost before it reached the server: the read installs, but the server holds
    // something else, so nothing is announced.
    await t.title.fill('Never Saved');
    await page.route((url) => url.pathname === `/notes/${t.alpha.id}`, (route) => (route.request().method() === 'POST'
      ? route.abort('connectionreset') : route.fallback()), { times: 1 });
    const read = page.waitForResponse((response) => new URL(response.url()).pathname === `/notes/${t.alpha.id}`
      && response.request().method() === 'GET');
    await t.save.click();
    expect((await read).status()).toBe(200);
    await page.waitForTimeout(300);
    await expect(t.title).toHaveValue('Never Saved');
    expect(t.saved(t.alpha).title).toBe('Reconciled Title');
    expect(t.log.refreshes).toEqual([]);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    expect(await t.committed()).toEqual([]);
    expect(t.log.posts).toHaveLength(3);
    await t.kept();
  });
});

test('F2: a failed refresh after a reconciled save keeps the cards, says nothing was saved, and Retry only reads', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    let failNext = true;
    await page.route((url) => url.pathname === t.hostPath, async (route) => {
      if (failNext && route.request().method() === 'GET' && route.request().resourceType() === 'fetch') {
        failNext = false;
        await route.fulfill({ status: 500, contentType: 'text/html', body: '<p>broken</p>' });
        return;
      }
      await route.fallback();
    });
    await t.open(t.alpha);
    await draftReconciled(t, page);
    await commitThenDrop(page, t.alpha);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect(t.refreshNote).toHaveText('Related Notes could not be updated, so they may be out of date.');
    await expect(t.retry).toHaveText('Retry refresh');
    await expect(t.feedback).not.toContainText(/saved/i);
    await expect(t.noteTitle(t.alpha)).toHaveText('Alpha Page');
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(t.alpha.id)]);

    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    await t.retry.click();
    await expect(t.noteTitle(t.alpha)).toHaveText('Reconciled Title');
    await expect(t.refreshNote).toHaveCount(0);
    await expect(t.retry).toHaveCount(0);
    await expect(t.edit(t.alpha)).toBeFocused();
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET', 'GET']);
    expect(await t.committed()).toEqual([]);
    await t.kept();
  });
});

test('F2: a reconciled read answering after its dialog was replaced refreshes the page and leaves the new editor alone', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);
    await draftReconciled(t, page);
    const read = await hold(page, `/notes/${t.alpha.id}`, 'GET');
    await commitThenDrop(page, t.alpha);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await read.arrived;

    // Settled once the draft is discarded, so Beta's Edit replaces it.
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(t.beta);
    await t.title.fill('Beta Draft');
    read.release();

    await expect(t.noteTitle(t.alpha)).toHaveText('Reconciled Title');
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(t.alpha.id)]);
    await expect(t.dialog).toBeVisible();
    await expect(page.locator('#note-form')).toHaveAttribute('action', `/notes/${t.beta.id}`);
    await expect(t.title).toHaveValue('Beta Draft');
    await t.type(' still editable');
    expect(await t.markdown()).toContain('still editable');
    await expect(t.feedback).not.toContainText('could not be read again');
    await expect(page.locator('[data-chapter-refresh-note]')).toHaveCount(0);
    await expect(t.refreshNote).toHaveCount(0);
    expect(await page.locator('#note-edit-dialog').count()).toBe(1);
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET']);
    expect(await t.committed()).toEqual([]);
    expect(t.saved(t.beta).title).toBe('Beta Page');
    await t.kept();
  });
});

// ─── Milestone 2 F2-F1 ───────────────────────────────────────────────────────
// (P2) The server trims a saved title (note-service.js normalizeTitle), so a
// reconciling read holds the trimmed title the draft was saved as.
// (P2) A reconciling read must hold the whole saved state: an omitted or
// malformed field is not an empty one, so it confirms nothing, is not adopted
// as the saved values, and the draft stays unsaved.

function dialogBaseline(page) {
  return page.locator('#note-edit-dialog [data-note-dialog-baseline]')
    .evaluate((node) => JSON.parse(node.textContent));
}

// The next POST of this Page never reaches the server; the read after it answers
// with its saved values passed through mutate(). Resolves once rewritten.
async function lostWithRewrittenRead(page, note, mutate) {
  let posted = false;
  let rewrote = false;
  let rewritten;
  const done = new Promise((resolve) => { rewritten = resolve; });
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    const request = route.request();
    if (request.method() === 'POST' && !posted) {
      posted = true;
      return route.abort('connectionreset');
    }
    if (request.method() !== 'GET' || !posted || rewrote || request.resourceType() !== 'fetch') return route.fallback();
    rewrote = true;
    const response = await route.fetch();
    const pattern = /(<script type="application\/json" data-note-dialog-baseline>)([\s\S]*?)(<\/script>)/;
    const html = await response.text();
    expect(html).toMatch(pattern);
    const body = html.replace(pattern, (whole, open, json, close) => {
      const values = JSON.parse(json);
      mutate(values);
      return open + JSON.stringify(values).replace(/</g, '\\u003c') + close;
    });
    await route.fulfill({ response, body });
    rewritten();
  });
  return { rewritten: done };
}

async function expectUnreconciledDraft(t, page, saved) {
  await page.waitForTimeout(400);
  await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
  expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
  expect(t.log.refreshes).toEqual([]);
  expect(await t.committed()).toEqual([]);
  // The rendered saved values stay: nothing incomplete was adopted.
  expect(await dialogBaseline(page)).toMatchObject(saved);
  await expect(t.dialog).toBeVisible();
  // Still unsaved: Close asks before the draft is discarded.
  await t.close.click();
  await expect(t.confirmation).toBeVisible();
  await t.confirmation.getByRole('button', { name: 'Discard' }).click();
  await expect(t.dialog).toBeHidden();
}

test('F2-F1: a lost save the server stored with a trimmed title reconciles and refreshes Related Notes', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);
    await t.title.fill('  Trimmed Saved Title  ');
    await commitThenDrop(page, t.alpha);
    await t.save.click();

    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect(t.noteTitle(t.alpha)).toHaveText('Trimmed Saved Title');
    expect(t.saved(t.alpha).title).toBe('Trimmed Saved Title');
    expect((await dialogBaseline(page)).title).toBe('Trimmed Saved Title');
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(1);
    expect(t.log.refreshes).toEqual(['GET']);
    expect(await t.committed()).toEqual([]);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(t.alpha.id)]);
    await t.kept();
  });
});

test('F2-F1: a reconciling read without assetIds confirms no removal and keeps the draft unsaved', async ({ page }) => {
  await withProject(page, async (t) => {
    t.noteService.updateNote(t.alpha.id, {
      title: 'Alpha Page', content: 'Alpha body', projectIds: [t.project.id], assetIds: [t.art.id],
    });
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);
    await setAssociations(t, page, { asset: false });
    const { rewritten } = await lostWithRewrittenRead(page, t.alpha, (values) => { delete values.assetIds; });
    await t.save.click();
    await rewritten;
    await expectUnreconciledDraft(t, page, { assetIds: [String(t.art.id)], projectIds: [String(t.project.id)] });
    expect(t.saved(t.alpha).assetIds).toEqual([t.art.id]);
    await expect(t.card(t.alpha).locator(`[data-project-related-note-asset="${t.art.id}"]`)).toHaveCount(1);
    expect(t.log.posts).toHaveLength(1);
    await t.kept();
  });
});

test('F2-F1: a reconciling read without projectIds confirms no unlink and keeps the draft unsaved', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);
    await setAssociations(t, page, { project: false });
    const { rewritten } = await lostWithRewrittenRead(page, t.alpha, (values) => { delete values.projectIds; });
    await t.save.click();
    await rewritten;
    await expectUnreconciledDraft(t, page, { assetIds: [], projectIds: [String(t.project.id)] });
    expect(t.saved(t.alpha).projectIds).toEqual([t.project.id]);
    await expect(t.card(t.alpha)).toHaveCount(1);
    expect(t.log.posts).toHaveLength(1);
    await t.kept();
  });
});

test('F2-F1: malformed saved values in a reconciling read are not normalized into a saved state', async ({ page }) => {
  await withProject(page, async (t) => {
    t.noteService.updateNote(t.alpha.id, {
      title: 'Alpha Page', content: 'Alpha body', projectIds: [t.project.id], assetIds: [t.art.id],
    });
    await t.visit();
    await watchReconciled(page);
    // Each would read as the draft's removal if coerced (String / Array.from).
    const cases = [
      { name: 'assetIds null', draft: { asset: false }, mutate: (v) => { v.assetIds = null; } },
      { name: 'assetIds object', draft: { asset: false }, mutate: (v) => { v.assetIds = {}; } },
      { name: 'projectIds number', draft: { project: false }, mutate: (v) => { v.projectIds = 0; } },
      { name: 'title array', draft: { asset: false }, mutate: (v) => { v.title = [v.title]; v.assetIds = []; } },
    ];
    for (const { name, draft, mutate } of cases) {
      await test.step(name, async () => {
        await t.open(t.alpha);
        await setAssociations(t, page, draft);
        const { rewritten } = await lostWithRewrittenRead(page, t.alpha, mutate);
        await t.save.click();
        await rewritten;
        await expectUnreconciledDraft(t, page, {
          title: 'Alpha Page', assetIds: [String(t.art.id)], projectIds: [String(t.project.id)],
        });
        await page.unrouteAll({ behavior: 'wait' });
      });
    }
    expect(t.saved(t.alpha)).toMatchObject({ projectIds: [t.project.id], assetIds: [t.art.id], title: 'Alpha Page' });
    expect(t.log.posts).toHaveLength(cases.length);
    expect(await t.committed()).toEqual([]);
    await t.kept();
  });
});

test('F2-F1: a complete read with explicitly empty connections still reconciles a lost save', async ({ page }) => {
  await withProject(page, async (t) => {
    // Alpha relates through its asset alone: its saved projectIds are [].
    t.noteService.updateNote(t.alpha.id, {
      title: 'Alpha Page', content: 'Alpha body', projectIds: [], assetIds: [t.art.id],
    });
    await t.visit();
    await watchReconciled(page);
    await t.open(t.alpha);
    await t.title.fill('Asset Only Title');
    await commitThenDrop(page, t.alpha);
    await t.save.click();
    await expect(t.noteTitle(t.alpha)).toHaveText('Asset Only Title');
    expect(await dialogBaseline(page)).toMatchObject({ projectIds: [], assetIds: [String(t.art.id)] });
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    // Beta has no assets: its saved assetIds are [].
    await t.open(t.beta);
    await t.title.fill('No Assets Title');
    await commitThenDrop(page, t.beta);
    await t.save.click();
    await expect(t.noteTitle(t.beta)).toHaveText('No Assets Title');
    expect(await dialogBaseline(page)).toMatchObject({ projectIds: [String(t.project.id)], assetIds: [] });
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(t.alpha.id), String(t.beta.id)]);
    expect(t.log.posts).toHaveLength(2);
    expect(t.log.refreshes).toEqual(['GET', 'GET']);
    expect(await t.committed()).toEqual([]);
    await t.kept();
  });
});


// Notes Editor WP01 pilot: Project Detail's Edit Note uses one CodeMirror 6
// Markdown source editor in the Notes host's shadow root (so the production
// CSP's style-src 'self' holds), under a CreatorCrate toolbar in the form's DOM.
async function collectPolicyViolations(page) {
  await page.addInitScript(() => {
    window.__policyViolations = [];
    document.addEventListener('securitypolicyviolation', (event) => {
      window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
    });
  });
  return () => page.evaluate(() => window.__policyViolations);
}

const shadowFacts = (dialog) => dialog.locator('#content-editor').evaluate((host) => {
  const root = host.shadowRoot;
  const scroller = root.querySelector('.cm-scroller');
  const toolbar = host.parentElement.querySelector('.notes-cm-toolbar').getBoundingClientRect();
  return {
    styleElements: document.querySelectorAll('style').length + root.querySelectorAll('style').length,
    adoptedSheets: root.adoptedStyleSheets.length,
    cursorLayer: Boolean(root.querySelector('.cm-cursorLayer')),
    host: host.getBoundingClientRect().toJSON(),
    editor: root.querySelector('.cm-editor').getBoundingClientRect().toJSON(),
    clippedControls: [...host.parentElement.querySelectorAll('.notes-cm-button')]
      .filter((button) => {
        const box = button.getBoundingClientRect();
        return box.left < toolbar.left - 0.5 || box.right > toolbar.right + 0.5 || box.bottom > toolbar.bottom + 0.5;
      }).length,
    scrollHeight: scroller.scrollHeight,
    clientHeight: scroller.clientHeight,
    formNames: [...new FormData(host.closest('form')).keys()],
  };
});

// Replaces the whole source, then selects the last `count` characters.
async function freshSource(page, t, text, count = 0) {
  await t.editor.click();
  await page.keyboard.press('Control+A');
  await page.keyboard.press('Delete');
  if (text) await page.keyboard.insertText(text);
  for (let i = 0; i < count; i += 1) await page.keyboard.press('Shift+ArrowLeft');
}

test('WP01: one CodeMirror source editor mounts under the production CSP, bounded, named and keyboard-operable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const long = Array.from({ length: 200 }, (_, index) => `Line ${index + 1} with **bold** and \`code\``).join('\n');
    const longNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Long Page', content: long, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toContain("style-src 'self'");
    expect(response.headers()['content-security-policy']).not.toMatch(/style-src [^;]*unsafe-inline/);
    await t.visit();
    await t.open(longNote);

    // One source editor: no Toast UI, no preview, no mode switch, nothing rendered.
    await expect(t.dialog.locator('.cm-editor')).toHaveCount(1);
    await expect(t.dialog.locator('[contenteditable="true"]')).toHaveCount(1);
    await expect(t.dialog.locator('.toastui-editor-defaultUI, .toastui-editor-mode-switch')).toHaveCount(0);
    await expect(t.dialog.locator('#content')).toBeHidden();
    await expect(t.editor).toContainText('Line 1 with **bold** and `code`');

    // CodeMirror styles its shadow root with adopted sheets: no <style> is refused.
    const facts = await shadowFacts(t.dialog);
    expect(facts.styleElements).toBe(0);
    expect(facts.adoptedSheets).toBeGreaterThan(0);
    expect(facts.cursorLayer).toBe(true);
    // The long note scrolls inside the bounded editor, which fills the host.
    // UX-WP01-F6: a little taller by default (62vh, was 55vh).
    expect(facts.host.height).toBeLessThanOrEqual(0.62 * page.viewportSize().height + 4);
    expect(Math.abs(facts.editor.height - facts.host.height)).toBeLessThanOrEqual(2);
    expect(facts.editor.width).toBeGreaterThanOrEqual(facts.host.width - 4);
    expect(facts.scrollHeight).toBeGreaterThan(facts.clientHeight * 3);
    expect((await t.dialog.boundingBox()).height).toBeLessThanOrEqual(page.viewportSize().height);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await expect.poll(() => t.dialog.locator('#content-editor .cm-scroller').evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
    // Neither the toolbar's fields nor CodeMirror's search fields join the form.
    expect(facts.formNames).toEqual(['_csrf', 'title', 'content', 'projectIds[]', 'assetIds[]']);

    // A named textbox inside the labelled group; the visible label focuses it.
    await expect(t.editor).toHaveAccessibleName('Content');
    await expect(t.dialog.locator('#content-editor')).toHaveAttribute('role', 'group');
    await expect(t.dialog.locator('#content-editor')).toHaveAccessibleName('Content');
    await t.title.focus();
    await t.dialog.locator('label[for="content"]').click();
    await expect(t.editor).toBeFocused();

    // Tab order: title, the toolbar (one stop), the Markdown help toggle (the
    // collapsed strip hides its topic picker and, UX-WP01-F6, Keep open), the
    // editor, then Connections, and back; Tab never indents.
    const helpToggle = t.dialog.getByRole('button', { name: 'Markdown help' });
    await expect(helpToggle).toHaveAttribute('aria-expanded', 'false');
    await expect(t.dialog.locator('.notes-cm-help-keep')).toBeHidden();
    await t.title.focus();
    await page.keyboard.press('Tab');
    await expect(t.tool('Heading')).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(helpToggle).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(t.editor).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(t.dialog.locator('#note-projects-form summary')).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(t.editor).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(helpToggle).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(t.tool('Heading')).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(t.title).toBeFocused();
    expect(await t.markdown()).toBe(long);

    // Escape from the editor closes the clean dialog; focus returns to Edit.
    await t.editor.click();
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(longNote)).toBeFocused();
    expect(t.log.posts).toHaveLength(0);

    // Narrow and short: the toolbar wraps without clipping, the page does not
    // scroll sideways, and the editor still scrolls inside its frame.
    await page.setViewportSize({ width: 390, height: 640 });
    await t.open(longNote);
    const narrow = await shadowFacts(t.dialog);
    expect(narrow.clippedControls).toBe(0);
    expect(narrow.editor.width).toBeGreaterThanOrEqual(narrow.host.width - 4);
    expect(narrow.scrollHeight).toBeGreaterThan(narrow.clientHeight);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
    expect(await violations()).toEqual([]);
  });
});

test('WP01: the toolbar and shortcuts format the Markdown source, keep the selection, and undo step by step', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    // Native, named buttons.
    const names = await t.toolbar.locator('button').evaluateAll((buttons) => buttons
      .filter((button) => !button.closest('[role="menu"], [role="dialog"]'))
      .map((button) => `${button.type}:${button.getAttribute('aria-label')}`));
    expect(names).toEqual([
      'button:Heading', 'button:Bold', 'button:Italic', 'button:Strikethrough',
      'button:Quote', 'button:Bullet list', 'button:Numbered list', 'button:Task list',
      'button:Link', 'button:Inline code', 'button:Code block',
      'button:Horizontal rule',
      'button:Insert table', 'button:Edit table',
      // WP03B-1: navigation, apart from formatting, beside Find.
      'button:Undo', 'button:Redo', 'button:Go to heading', 'button:Go to line', 'button:Find and replace',
    ]);
    await expect(t.tool('Undo')).toBeDisabled();
    await expect(t.tool('Redo')).toBeDisabled();
    await expect(t.tool('Edit table')).toBeDisabled();

    // Inline marks wrap the selection, which stays on the same text.
    for (const [name, mark] of [['Bold', '**'], ['Italic', '*'], ['Strikethrough', '~~'], ['Inline code', '`']]) {
      await freshSource(page, t, 'a word here', 9);
      await t.tool(name).click();
      await expect.poll(t.markdown).toBe(`a ${mark}word here${mark}`);
      await page.keyboard.type('X');
      await expect.poll(t.markdown).toBe(`a ${mark}X${mark}`);
    }
    // Applied again, a mark comes off; edge whitespace stays outside the marks.
    await freshSource(page, t, 'word ', 5);
    await page.keyboard.press('Control+b');
    await expect.poll(t.markdown).toBe('**word** ');
    await page.keyboard.press('Control+b');
    await expect.poll(t.markdown).toBe('word ');
    // Shortcuts, and a placeholder to type over with nothing selected.
    await freshSource(page, t, 'word', 4);
    await page.keyboard.press('Control+i');
    await expect.poll(t.markdown).toBe('*word*');
    await freshSource(page, t, 'word', 4);
    await page.keyboard.press('Control+e');
    await expect.poll(t.markdown).toBe('`word`');
    await freshSource(page, t, '');
    await page.keyboard.press('Control+b');
    await page.keyboard.type('typed');
    await expect.poll(t.markdown).toBe('**typed**');

    // WP01-F3 F1: Ctrl+D's touching selections are formatted as one span (never
    // `**aa****aa**`), checked as a whole and undone in one step.
    const selections = () => t.dialog.locator('#content-editor .cm-selectionBackground').count();
    await freshSource(page, t, 'aaaa');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Control+d');
    await expect.poll(selections).toBe(2);
    await page.keyboard.press('Control+b');
    await expect.poll(t.markdown).toBe('**aaaa**');
    expect(renderMarkdown(await t.markdown())).toBe('<p><strong>aaaa</strong></p>\n');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('aaaa');
    await freshSource(page, t, 'aaaa');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Control+d');
    await expect.poll(selections).toBe(2);
    await t.tool('Inline code').click();
    await expect.poll(t.markdown).toBe('`aaaa`');
    expect(renderMarkdown(await t.markdown())).toBe('<p><code>aaaa</code></p>\n');
    // Both selections are kept: typing replaces each one.
    await page.keyboard.type('b');
    await expect.poll(t.markdown).toBe('`bb`');
    // Separate Ctrl+D selections are each formatted, in one Undo step.
    await freshSource(page, t, 'aa bb aa');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.press('Control+d');
    await expect.poll(selections).toBe(2);
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe('**aa** bb **aa**');
    expect(renderMarkdown(await t.markdown())).toBe('<p><strong>aa</strong> bb <strong>aa</strong></p>\n');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('aa bb aa');

    // WP01-F3 F2: a refused Inline Code between keystrokes is no Undo step, so
    // the typing around it is undone together (after a pause, so the `x` the
    // source starts with is its own step).
    await freshSource(page, t, 'x');
    await page.waitForTimeout(700);
    await page.keyboard.type('`');
    await t.tool('Inline code').click();
    await page.keyboard.type('z');
    await expect.poll(t.markdown).toBe('x`z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('x');

    // Line formats apply to every selected line and toggle off.
    await freshSource(page, t, 'one\ntwo');
    await page.keyboard.press('Control+A');
    await t.tool('Bullet list').click();
    await expect.poll(t.markdown).toBe('- one\n- two');
    await t.tool('Numbered list').click();
    await expect.poll(t.markdown).toBe('1. one\n2. two');
    await t.tool('Task list').click();
    await expect.poll(t.markdown).toBe('- [ ] one\n- [ ] two');
    await t.tool('Task list').click();
    await expect.poll(t.markdown).toBe('one\ntwo');
    await t.tool('Quote').click();
    await expect.poll(t.markdown).toBe('> one\n> two');
    await t.tool('Quote').click();
    await expect.poll(t.markdown).toBe('one\ntwo');
    // F1: a checked task stays checked; a selection ending at the next line's
    // start (F4) does not take that line; code spans hold their backticks.
    await freshSource(page, t, '- [x] done\n- todo');
    await page.keyboard.press('Control+A');
    await t.tool('Task list').click();
    await expect.poll(t.markdown).toBe('- [x] done\n- [ ] todo');
    await freshSource(page, t, 'one\ntwo');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('Shift+ArrowDown');
    await t.tool('Heading').click();
    await t.dialog.getByRole('menu', { name: 'Heading' }).getByRole('menuitem', { name: 'Heading 1' }).click();
    await expect.poll(t.markdown).toBe('# one\ntwo');
    await freshSource(page, t, 'use a`b', 3);
    await t.tool('Inline code').click();
    await expect.poll(t.markdown).toBe('use ``a`b``');
    await freshSource(page, t, 'a \\**word**');
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowLeft');
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('Shift+ArrowLeft');
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe('a \\****word****');
    // F2: literal stars beside the selection stay; a code span that would
    // merge with its neighbours is not made; an existing task keeps its `*`.
    await freshSource(page, t, 'a** word **b');
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('ArrowLeft');
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('Shift+ArrowLeft');
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe('a** **word** **b');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('a** word **b');
    await freshSource(page, t, '`a`word`b`');
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowLeft');
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('Shift+ArrowLeft');
    await t.tool('Inline code').click();
    await page.keyboard.type('!');
    // Unchanged by the click: typing replaced the still-selected word.
    await expect.poll(t.markdown).toBe('`a`!`b`');
    await freshSource(page, t, '* [X] done\n- todo');
    await page.keyboard.press('Control+A');
    await t.tool('Task list').click();
    await expect.poll(t.markdown).toBe('* [X] done\n- [ ] todo');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('* [X] done\n- todo');
    // Enter continues a list (CodeMirror's Markdown keymap).
    await freshSource(page, t, '- first');
    await page.keyboard.press('Enter');
    await page.keyboard.type('second');
    await expect.poll(t.markdown).toBe('- first\n- second');

    // Heading menu by keyboard: ArrowDown opens it, Escape closes only the menu.
    await freshSource(page, t, 'Topic');
    await t.tool('Heading').focus();
    await page.keyboard.press('ArrowDown');
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    await expect(headingMenu).toBeVisible();
    await expect(t.tool('Heading')).toHaveAttribute('aria-expanded', 'true');
    await expect(headingMenu.getByRole('menuitem', { name: 'Heading 1' })).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(headingMenu).toBeHidden();
    await expect(t.tool('Heading')).toBeFocused();
    await expect(t.dialog).toBeVisible();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await expect(headingMenu.getByRole('menuitem', { name: 'Heading 2' })).toBeFocused();
    await page.keyboard.press('Enter');
    await expect.poll(t.markdown).toBe('## Topic');
    await expect(t.editor).toBeFocused();
    await t.tool('Heading').click();
    await headingMenu.getByRole('menuitem', { name: 'Paragraph' }).click();
    await expect.poll(t.markdown).toBe('Topic');

    // Roving focus: arrow keys move between enabled controls.
    await t.tool('Heading').focus();
    await page.keyboard.press('ArrowRight');
    await expect(t.tool('Bold')).toBeFocused();
    await page.keyboard.press('End');
    await expect(t.tool('Find and replace')).toBeFocused();
    await page.keyboard.press('Home');
    await expect(t.tool('Heading')).toBeFocused();

    // Link: selected text keeps its label and the address is selected to replace.
    await freshSource(page, t, 'see site', 4);
    await page.keyboard.press('Control+k');
    await expect.poll(t.markdown).toBe('see [site](https://)');
    await page.keyboard.type('https://example.com/a');
    await expect.poll(t.markdown).toBe('see [site](https://example.com/a)');

    // Paste, and a URL pasted over a selection becomes a link.
    await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin: t.origin });
    await freshSource(page, t, 'go here', 4);
    await page.evaluate(() => navigator.clipboard.writeText('https://example.com/b'));
    await page.keyboard.press('Control+v');
    await expect.poll(t.markdown).toBe('go [here](https://example.com/b)');
    await page.evaluate(() => navigator.clipboard.writeText('pasted\ntext'));
    await page.keyboard.press('Control+End');
    await page.keyboard.press('Control+v');
    await expect.poll(t.markdown).toBe('go [here](https://example.com/b)pasted\ntext');

    // Undo and Redo: one step per command, from the keyboard and the toolbar.
    await freshSource(page, t, 'keep word', 4);
    await t.tool('Bold').click();
    await t.tool('Italic').click();
    await expect.poll(t.markdown).toBe('keep ***word***');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('keep **word**');
    await expect(t.tool('Redo')).toBeEnabled();
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe('keep word');
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe('keep **word**');
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe('keep ***word***');
    await expect(t.tool('Redo')).toBeDisabled();

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha).content).toBe('Alpha body');
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP01: search and replace find, step, replace and undo in the source; Escape closes only the search', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const panel = t.dialog.locator('#content-editor .cm-search');
    const find = panel.locator('input[name="search"]');
    const replace = panel.locator('input[name="replace"]');
    const selected = t.dialog.locator('#content-editor .cm-searchMatch-selected');
    await freshSource(page, t, 'alpha beta Alpha gamma ALPHA');
    await page.keyboard.press('Control+Home');

    await page.keyboard.press('Control+f');
    await expect(find).toBeFocused();
    await expect(t.tool('Find and replace')).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.type('alpha');
    // Highlighted matches (case-insensitive by default).
    await expect(t.dialog.locator('#content-editor .cm-searchMatch')).toHaveCount(3);
    // Enter and Shift+Enter step forward and back through them.
    await page.keyboard.press('Enter');
    await expect(selected).toHaveText('alpha');
    await page.keyboard.press('Enter');
    await expect(selected).toHaveText('Alpha');
    await page.keyboard.press('Enter');
    await expect(selected).toHaveText('ALPHA');
    await page.keyboard.press('Shift+Enter');
    await expect(selected).toHaveText('Alpha');
    await panel.locator('input[name="case"]').check();
    await expect(t.dialog.locator('#content-editor .cm-searchMatch')).toHaveCount(1);
    await panel.locator('input[name="case"]').uncheck();
    await expect(t.dialog.locator('#content-editor .cm-searchMatch')).toHaveCount(3);
    expect(t.log.posts).toHaveLength(0);

    // Replace the current match, then all of them.
    await replace.fill('omega');
    await panel.getByRole('button', { name: 'replace', exact: true }).click();
    await expect.poll(t.markdown).toBe('alpha beta omega gamma ALPHA');
    await panel.getByRole('button', { name: 'replace all' }).click();
    await expect.poll(t.markdown).toBe('omega beta omega gamma omega');

    // Escape closes the search, not the dialog, and returns to the source.
    await replace.focus();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeFocused();
    await expect(t.tool('Find and replace')).toHaveAttribute('aria-pressed', 'false');

    // Each replacement is one Undo.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('alpha beta omega gamma ALPHA');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('alpha beta Alpha gamma ALPHA');

    // The toolbar opens and closes the same search.
    await t.tool('Find and replace').click();
    await expect(find).toBeFocused();
    await t.tool('Find and replace').click();
    await expect(panel).toHaveCount(0);

    // With the search closed, Escape still closes the dialog (after its guard).
    await t.editor.click();
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
  });
});

// F3: typing at once after Replace All, next to the replaced text, is inside
// CodeMirror's grouping delay; it must still be an Undo step of its own.
test('WP01-F1: Replace All and the typing right after it undo and redo as separate steps', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const panel = t.dialog.locator('#content-editor .cm-search');
    await freshSource(page, t, 'cat cat');
    await page.keyboard.press('Control+Home');
    for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowRight');
    await page.keyboard.press('Control+f');
    await panel.locator('input[name="search"]').fill('cat');
    await panel.locator('input[name="replace"]').fill('dog');
    const replaceAll = panel.getByRole('button', { name: 'replace all' });
    await replaceAll.focus();
    // Replace All, back to the source, and type: all at once.
    await page.keyboard.press('Enter');
    await page.keyboard.press('Escape');
    await page.keyboard.type('!');
    await expect.poll(t.markdown).toBe('dog! dog');

    // First Undo takes back only the typing (keyboard), the second the
    // replacement (toolbar); Redo brings them back in order, both ways.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('dog dog');
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe('cat cat');
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe('dog dog');
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe('dog! dog');
    await expect(t.tool('Redo')).toBeDisabled();

    // A single Replace is its own step too.
    await freshSource(page, t, 'cat cat');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('Control+f');
    await panel.locator('input[name="search"]').fill('cat');
    await panel.locator('input[name="replace"]').fill('dog');
    await panel.locator('input[name="search"]').press('Enter');
    await expect(t.dialog.locator('#content-editor .cm-searchMatch-selected')).toHaveText('cat');
    await panel.getByRole('button', { name: 'replace', exact: true }).focus();
    await page.keyboard.press('Enter');
    await page.keyboard.press('Escape');
    await page.keyboard.press('Control+Home');
    for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowRight');
    await page.keyboard.type('!');
    await expect.poll(t.markdown).toBe('dog! cat');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('dog cat');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('cat cat');

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
  });
});

test('WP01: tables are inserted and gain rows in place; unsafe tables are refused untouched', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const tablePopup = t.dialog.getByRole('dialog', { name: 'Insert table' });
    const status = t.dialog.locator('.notes-cm-status');
    // WP03B-2: Add table row is Insert row below in the Edit table menu.
    const addRow = async () => {
      await t.tool('Edit table').click();
      // Chosen from the keyboard: it may be marked unavailable (aria-disabled).
      await t.dialog.getByRole('menu', { name: 'Edit table' }).getByRole('menuitem', { name: 'Insert row below' }).focus();
      await page.keyboard.press('Enter');
    };

    // Insert: a sized table on lines of its own, its first header selected.
    await freshSource(page, t, 'Intro\nOutro');
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('End');
    await t.tool('Insert table').click();
    await expect(tablePopup).toBeVisible();
    await expect(tablePopup.getByLabel('Columns')).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(tablePopup).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await t.tool('Insert table').click();
    await tablePopup.getByLabel('Columns').fill('2');
    await tablePopup.getByLabel('Rows').fill('1');
    await tablePopup.getByLabel('Rows').press('Enter');
    // After the whole paragraph, never between its lines (WP03B-2-F1).
    await expect.poll(t.markdown).toBe([
      'Intro', 'Outro', '', '| Column 1 | Column 2 |', '| -------- | -------- |', '|          |          |',
    ].join('\n'));
    await page.keyboard.type('Name');
    await expect.poll(t.markdown).toContain('| Name | Column 2 |');
    expect(t.log.posts).toHaveLength(0);

    // Add row: below the caret's row, everything around it unchanged.
    const source = ['Para one', '', '| A | B |', '| --- | :-: |', '| 1 | 2 |', '| 3 | 4 |', '', 'Para two'].join('\n');
    await freshSource(page, t, source);
    await page.keyboard.press('Control+Home');
    await expect(t.tool('Edit table')).toBeDisabled();
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('ArrowDown');
    await expect(t.tool('Edit table')).toBeEnabled();
    await addRow();
    await expect.poll(t.markdown).toBe(source.replace('| 1 | 2 |', '| 1 | 2 |\n|   |   |'));
    await page.keyboard.type('x');
    await expect.poll(t.markdown).toBe(source.replace('| 1 | 2 |', '| 1 | 2 |\n| x  |   |'));
    // From the header, the new row goes first in the body.
    await page.keyboard.press('Control+Home');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await addRow();
    await expect.poll(t.markdown).toBe(source.replace('| --- | :-: |', '| --- | :-: |\n|   |   |').replace('| 1 | 2 |', '| 1 | 2 |\n| x  |   |'));
    // History: each row is one Undo.
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);

    // A table whose cells could hide a pipe is refused, unchanged, with a reason.
    const complex = ['| A | B |', '| --- | --- |', '| `a|b` | 2 |'].join('\n');
    await freshSource(page, t, complex);
    await expect(t.tool('Edit table')).toBeEnabled();
    await addRow();
    await expect(status).toHaveText(/too complex/);
    expect(await t.markdown()).toBe(complex);
    await page.keyboard.type('!');
    await expect(status).toHaveText('');
    // F5: an ordinary table without outer pipes gains a row in its own style.
    const bare = ['A | B', '--- | :-:', '1 | 2'].join('\n');
    await freshSource(page, t, bare);
    await expect(t.tool('Edit table')).toBeEnabled();
    await addRow();
    await expect.poll(t.markdown).toBe(`${bare}\n | `);
    await page.keyboard.type('x');
    await expect.poll(t.markdown).toBe(`${bare}\n x| `);
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(bare);
    // F2: a three-space-indented table's new row is never four spaces in (code),
    // and a pipeless short body row is a row like any other.
    const indented = ['   A | B', '   --- | ---', '   1 | 2'].join('\n');
    await freshSource(page, t, indented);
    await addRow();
    await expect.poll(t.markdown).toBe(`${indented}\n   | `);
    await page.keyboard.type('x');
    await expect.poll(t.markdown).toBe(`${indented}\n   x| `);
    const short = ['| A | B |', '| --- | --- |', '1'].join('\n');
    await freshSource(page, t, short);
    await addRow();
    await expect.poll(t.markdown).toBe(`${short}\n|   |   |`);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(short);
    // Table-like text in a code block is not a table.
    await freshSource(page, t, '```\n| a | b |\n| - | - |\n```');
    await page.keyboard.press('ArrowUp');
    await expect(t.tool('Edit table')).toBeDisabled();

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
  });
});

test('WP01: fenced code blocks are created, change language in place, and highlight their language', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const codeMenu = t.dialog.getByRole('menu', { name: 'Code block' });
    const language = async (name) => {
      await t.toolbar.getByRole('button', { name: /^Code block/ }).click();
      await codeMenu.getByRole('menuitem', { name, exact: true }).click();
    };

    // A new block from an empty line, caret inside; Python loads on demand.
    await freshSource(page, t, '');
    await language('Python');
    await expect.poll(t.markdown).toBe('```python\n\n```');
    await page.keyboard.type('def greet(name):');
    await expect.poll(t.markdown).toBe('```python\ndef greet(name):\n```');
    const keyword = t.dialog.locator('#content-editor .cm-line', { hasText: 'def greet' }).locator('span', { hasText: /^def$/ });
    await expect(keyword).toHaveCount(1);
    const keywordColor = await keyword.evaluate((node) => getComputedStyle(node).color);
    const plainColor = await t.editor.evaluate((node) => getComputedStyle(node).color);
    expect(keywordColor).not.toBe(plainColor);
    // Code lines read as code: monospace on their own background.
    await expect(t.dialog.locator('#content-editor .cm-notes-codeblock')).toHaveCount(3);
    expect(await t.dialog.locator('#content-editor .cm-notes-codeblock').first()
      .evaluate((node) => getComputedStyle(node).fontFamily)).toMatch(/Consolas|monospace|Mono/);

    // Inside a block, the menu changes its language only.
    await expect(t.toolbar.getByRole('button', { name: 'Code block language (python)' })).toBeVisible();
    await language('JavaScript');
    await expect.poll(t.markdown).toBe('```js\ndef greet(name):\n```');
    await freshSource(page, t, '```ts title\nconst a = 1;\n```');
    await page.keyboard.press('ArrowUp');
    await language('Shell');
    await expect.poll(t.markdown).toBe('```bash title\nconst a = 1;\n```');
    // F2: a fence inside a quote changes language in place; no second block.
    await freshSource(page, t, 'Lead\n\n> ```ts title\n> const a = 1;\n> ```\n\nTail');
    for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowUp');
    await expect(t.toolbar.getByRole('button', { name: 'Code block language (ts)' })).toBeVisible();
    await language('Shell');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```bash title\n> const a = 1;\n> ```\n\nTail');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```ts title\n> const a = 1;\n> ```\n\nTail');
    // F2: Plain text then JavaScript keep the quoted fence's title="x" as metadata.
    await freshSource(page, t, 'Lead\n\n> ```ts title="x"\n> const a = 1;\n> ```\n\nTail');
    for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowUp');
    await language('Plain text');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```text title="x"\n> const a = 1;\n> ```\n\nTail');
    // WP01-F3 F3: Plain text again changes nothing and adds no Undo step.
    await language('Plain text');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```text title="x"\n> const a = 1;\n> ```\n\nTail');
    await language('JavaScript');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```js title="x"\n> const a = 1;\n> ```\n\nTail');
    await expect(t.toolbar.getByRole('button', { name: 'Code block language (js)' })).toBeVisible();
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```text title="x"\n> const a = 1;\n> ```\n\nTail');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('Lead\n\n> ```ts title="x"\n> const a = 1;\n> ```\n\nTail');
    // A plain `text` fence stays exactly as written.
    await freshSource(page, t, '```text\nexample\n```');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('End');
    await language('Plain text');
    await page.keyboard.type('!');
    await expect.poll(t.markdown).toBe('```text\nexample!\n```');

    // Selected lines are wrapped; a caret in text puts the block after its line.
    await freshSource(page, t, 'const a = 1;\nconst b = 2;');
    await page.keyboard.press('Control+A');
    await language('JavaScript');
    await expect.poll(t.markdown).toBe('```js\nconst a = 1;\nconst b = 2;\n```');
    await expect(t.dialog.locator('#content-editor .cm-line', { hasText: 'const a' }).locator('span', { hasText: /^const$/ })).toHaveCount(1);
    await freshSource(page, t, 'Text');
    await language('JSON');
    await expect.poll(t.markdown).toBe('Text\n```json\n\n```');
    await page.keyboard.type('{"a": 1}');
    await expect.poll(t.markdown).toBe('Text\n```json\n{"a": 1}\n```');
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('Text');

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha).content).toBe('Alpha body');
  });
});

test('WP01: emptied and just-typed content save as shown, and Discard leaves nothing to undo', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await t.editor.click();
    await page.keyboard.press('Control+A');
    await page.keyboard.press('Delete');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha).content).toBe('');
    expect(t.log.posts[0].postData()).toMatch(/(^|&)content=(&|$)/);

    // Typed and saved from the keyboard at once: the post carries the last keystroke.
    await t.open(t.alpha);
    await expect.poll(t.markdown).toBe('');
    await t.editor.click();
    await page.keyboard.type('Quick words');
    await t.save.focus();
    await page.keyboard.press('Enter');
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.alpha).content).toBe('Quick words');

    // Discard restores the baseline in the editor, and Undo cannot bring the draft back.
    await t.open(t.alpha);
    await t.type(' throwaway');
    await t.tool('Bold').click();
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await t.markdown()).toBe('Quick words');
    await t.open(t.alpha);
    await expect(t.tool('Undo')).toBeDisabled();
    await t.editor.click();
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    expect(await t.markdown()).toBe('Quick words');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    expect(t.log.posts).toHaveLength(2);
  });
});

// Untrusted Markdown is source text only: CodeMirror renders nothing from it,
// so no media, frame or script appears and nothing is fetched on opening.
const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

test('WP01-F1: hostile Markdown stays source text, renders no media and fetches nothing', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const hostile = [
      '# Hostile',
      '![remote](https://images.example.invalid/remote.png)',
      '![local](/__probe/markdown-image.png "title")',
      '<img src="/__probe/html-image.png" onerror="window.__pwned = \'img\'">',
      '<script>window.__pwned = "script"</script>',
      '<iframe src="https://frames.example.invalid/"></iframe>',
      '<video src="/__probe/video.mp4" autoplay></video><audio src="/__probe/audio.mp3" autoplay></audio>',
      '<object data="/__probe/object.bin"></object><link rel="stylesheet" href="/__probe/style.css">',
      '<style>body { display: none }</style>',
      '[js link](javascript:window.__pwned=\'link\') and <a href="https://links.example.invalid/">raw</a>',
      '```html',
      '<img src="/__probe/fenced.png">',
      '```',
    ].join('\n');
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Hostile Page', content: hostile, projectIds: [t.project.id] });
    const requests = [];
    page.on('request', (request) => requests.push(request.url()));
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    const opened = requests.length;
    await t.open(note);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await page.waitForLoadState('networkidle');

    // Exactly the source, shown as text: nothing parsed into elements.
    expect(await t.markdown()).toBe(hostile);
    await expect(t.editor).toContainText('<script>window.__pwned = "script"</script>');
    await expect(t.editor).toContainText('![remote](https://images.example.invalid/remote.png)');
    const surfaces = await t.dialog.evaluate((dialog) => {
      const root = dialog.querySelector('#content-editor').shadowRoot;
      const active = 'img, picture, video, audio, source, iframe, frame, object, embed, script, link, style, canvas';
      // Any attribute anywhere in the dialog naming the hostile sources.
      const hostileRefs = [dialog, ...dialog.querySelectorAll('*'), ...root.querySelectorAll('*')]
        .flatMap((element) => [...element.attributes])
        .filter((attribute) => /__probe|example\.invalid|javascript:|onerror/i.test(attribute.value)
          || /^on/i.test(attribute.name)).length;
      return {
        // The Content field (toolbar, host, status): Asset Connections' own
        // thumbnails and the form's JSON baseline are app markup elsewhere.
        dialog: [...dialog.querySelector('#content-editor').parentElement.querySelectorAll(active)]
          .map((element) => element.outerHTML.slice(0, 120)),
        shadow: root.querySelectorAll(active).length,
        anchors: root.querySelectorAll('a[href]').length,
        hostileRefs,
        preview: dialog.querySelectorAll('.toastui-editor-md-preview, .toastui-editor-ww-container, [class*="preview"]').length,
        contentEditable: root.querySelectorAll('[contenteditable="true"]').length,
      };
    });
    expect(surfaces).toEqual({ dialog: [], shadow: 0, anchors: 0, hostileRefs: 0, preview: 0, contentEditable: 1 });
    expect(await page.evaluate(() => window.__pwned)).toBeUndefined();

    // Opening (and scrolling through) the editor fetched no image, media or
    // third-party resource: only this origin's own app requests.
    const afterOpen = requests.slice(opened);
    expect(afterOpen.filter((url) => url.includes('/__probe/'))).toEqual([]);
    expect(requests.filter((url) => !url.startsWith(t.origin))).toEqual([]);
    expect(await violations()).toEqual([]);

    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
  });
});

// WP04A-3 supersedes this test's last expectation: Create Note is now
// CodeMirror as well, never Toast UI.
test('WP01: CodeMirror loading after its dialog was replaced mounts only into the current one; Create Note uses it too', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    let release;
    const released = new Promise((resolve) => { release = resolve; });
    await page.route(/\/vite\/assets\/notes-editor-codemirror-[^/]+\.js$/, async (route) => {
      await released;
      await route.fallback();
    });
    await t.edit(t.alpha).click();
    await expect(t.dialog).toBeVisible();
    // The first dialog's form, kept to observe it once it leaves the page.
    const detached = await t.dialog.locator('#note-form').elementHandle();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.edit(t.beta).click();
    await expect(t.dialog.locator('#note-form')).toHaveAttribute('action', `/notes/${t.beta.id}`);
    // The module resolves inside Project Detail's one-second editor release delay.
    release();
    await expect(t.editor).toBeVisible();
    // A shadow root cannot be removed once attached: none on the detached host
    // means no editor was ever built there, now or before its delayed release.
    const lateFacts = () => detached.evaluate((form) => {
      const host = form.querySelector('[data-notes-editor-host]');
      return {
        connected: form.isConnected,
        shadowRoot: Boolean(host.shadowRoot),
        toolbar: Boolean(form.querySelector('.notes-cm-toolbar, .notes-cm-help, .notes-cm-status')),
        codemirrorClasses: form.querySelectorAll('.notes-editor--codemirror, .notes-editor-host--codemirror').length,
        hostRole: host.getAttribute('role'),
        bound: form.getAttribute('data-notes-editor-bound'),
      };
    });
    const factsInWindow = await lateFacts();
    expect(factsInWindow).toEqual({
      connected: false, shadowRoot: false, toolbar: false, codemirrorClasses: 0, hostRole: null, bound: null,
    });
    await expect(t.editor).toContainText('Beta body');
    await expect(page.locator('[data-notes-editor-host] .cm-editor')).toHaveCount(1);
    await expect(page.locator('.notes-cm-toolbar')).toHaveCount(1);
    await expect(page.locator('.notes-cm-help')).toHaveCount(1);
    await expect(page.locator('[data-notes-editor-source]')).toHaveCount(1);
    // Focus stays where the current dialog put it, never on a detached node.
    expect(await page.evaluate(() => document.activeElement?.isConnected)).toBe(true);
    // After the delayed release ran, the detached form still never gained one.
    await page.waitForTimeout(1200);
    expect(await lateFacts()).toEqual(factsInWindow);
    await detached.dispose();
    await t.type(' typed');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(t.beta).content).toBe('Beta body typed');
    expect(t.saved(t.alpha).content).toBe('Alpha body');

    // Project Detail's Create Note (WP04A-3): the same CodeMirror editor, one
    // live editor on the page once the Edit dialog it replaced is released.
    await page.locator('[data-project-related-notes-region] [data-project-related-note-create]').click();
    const create = page.locator('#project-note-create-dialog');
    await expect(create.locator('.cm-editor')).toHaveCount(1);
    await expect(create.locator('.notes-cm-toolbar')).toHaveCount(1);
    await expect(create.locator('.toastui-editor-defaultUI')).toHaveCount(0);
    await expect(page.locator('.cm-editor')).toHaveCount(1);
  });
});

// Notes Editor UX-WP01: the toolbar's tooltips are CreatorCrate's styled
// .asset-tooltip (no native title), and a collapsible Markdown help strip
// between the toolbar and the source explains the control pointed to or
// focused, or a topic chosen in its picker. Help never edits the source.
// UX-WP01-F5A: the strip starts collapsed unless "Keep help open" is checked,
// and its topic picker is CreatorCrate's styled single-select dropdown.
const help = (t) => {
  const strip = t.dialog.locator('.notes-cm-help');
  const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
  const dropdown = strip.locator('details.notes-cm-help-dropdown[data-cc-dropdown]');
  const trigger = dropdown.locator('summary');
  const option = (topic) => dropdown.locator(`label:has(> input[type="radio"][value="${topic}"])`);
  return {
    strip,
    toggle,
    body: strip.locator('.notes-cm-help-body'),
    current: strip.locator('.notes-cm-help-topic[data-current]'),
    // UX-WP01-F6: "Keep open", shown only while the help is expanded.
    keep: strip.getByRole('checkbox', { name: 'Keep open' }),
    // The same checkbox, found whether or not it is shown.
    keepInput: strip.locator('.notes-cm-help-keep input[type="checkbox"]'),
    dropdown,
    trigger,
    panel: dropdown.locator('.asset-filter-multiselect-panel'),
    option,
    // The topic the picker shows as selected.
    value: () => dropdown.locator('input[type="radio"]:checked').getAttribute('value'),
    expand: async () => {
      if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
      await expect(toggle).toHaveAttribute('aria-expanded', 'true');
    },
    // Opens the picker and chooses a topic, by mouse or by touch.
    choose: async (topic, { tap = false } = {}) => {
      if (tap) await trigger.tap();
      else await trigger.click();
      await expect(dropdown).toHaveAttribute('open', '');
      if (tap) await option(topic).tap();
      else await option(topic).click();
      // Choosing the topic already shown changes nothing, so close it as Escape would.
      if (await dropdown.evaluate((node) => node.open)) await trigger.press('Escape');
      await expect(dropdown).not.toHaveAttribute('open', '');
      // The pointer leaves the closed panel's place, which may be over the
      // toolbar, where a resting pointer would show that control's help.
      if (!tap) await trigger.page().mouse.move(0, 0);
    },
  };
};

const tooltipFacts = (button) => button.evaluate((node) => {
  const tip = getComputedStyle(node, '::after');
  return { content: tip.content, opacity: tip.opacity, display: tip.display, top: tip.top };
});

const editorFacts = (t) => t.dialog.locator('#content-editor').evaluate((host) => {
  const box = host.getBoundingClientRect();
  return { height: box.height, top: box.top };
});

test('UX-WP01: styled tooltips replace native titles; Markdown help follows hover and focus and collapses without touching the source', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    // The pointer that clicked Edit rests away from the toolbar.
    await page.mouse.move(0, 0);
    const h = help(t);

    // No native tooltips anywhere in the editor's toolbar or help.
    await expect(t.dialog.locator('.notes-editor--codemirror [title]')).toHaveCount(0);
    const tips = await t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => buttons.map((button) => ({
      name: button.getAttribute('aria-label'),
      styled: button.classList.contains('asset-tooltip'),
      tooltip: button.dataset.tooltip,
      keys: button.getAttribute('aria-keyshortcuts'),
    })));
    expect(tips.every((tip) => tip.styled)).toBe(true);
    expect(Object.fromEntries(tips.map((tip) => [tip.name, [tip.tooltip, tip.keys]]))).toEqual({
      Heading: ['Heading', null],
      Bold: ['Bold (Ctrl+B)', 'Control+B'],
      Italic: ['Italic (Ctrl+I)', 'Control+I'],
      Strikethrough: ['Strikethrough', null],
      Quote: ['Quote', null],
      'Bullet list': ['Bullet list', null],
      'Numbered list': ['Numbered list', null],
      'Task list': ['Task list', null],
      Link: ['Link (Ctrl+K)', 'Control+K'],
      'Inline code': ['Inline code (Ctrl+E)', 'Control+E'],
      'Code block': ['Code block', null],
      // WP03A: no shortcut is claimed for it.
      'Horizontal rule': ['Horizontal rule', null],
      'Insert table': ['Insert table', null],
      'Edit table': ['Edit table', null],
      // WP03B-1: Go to heading claims no shortcut; Go to line shows CodeMirror's own.
      'Go to heading': ['Go to heading', null],
      'Go to line': ['Go to line (Ctrl+Alt+G)', 'Control+Alt+G'],
      Undo: ['Undo (Ctrl+Z)', 'Control+Z'],
      Redo: ['Redo (Ctrl+Y)', 'Control+Y'],
      'Find and replace': ['Find and replace (Ctrl+F)', 'Control+F'],
    });
    // Each button's help is its accessible description.
    await expect(t.tool('Bold')).toHaveAccessibleDescription('Emphasize the selected text. With the cursor or a selection in bold text, remove its bold. Markdown: **text**');
    await expect(t.tool('Undo')).toHaveAccessibleDescription('Reverse the last edit.');

    // Collapsed by default (no saved preference: UX-WP01-F5A), on Markdown
    // basics, between the toolbar and the source; it expands on request.
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.toggle).toHaveAttribute('aria-controls', await h.body.getAttribute('id'));
    await expect(h.body).toBeHidden();
    await expect(h.keepInput).not.toBeChecked();
    await h.expand();
    await expect(h.body).toBeVisible();
    await expect(h.current).toHaveCount(1);
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Markdown basics');
    await expect.poll(h.value).toBe('general');
    const order = await t.dialog.locator('.notes-editor--codemirror').evaluate((wrapper) => [...wrapper.children]
      .map((child) => child.className.split(' ')[0]));
    expect(order.slice(0, 3)).toEqual(['notes-cm-toolbar', 'notes-cm-help', 'notes-editor-host']);

    await freshSource(page, t, 'keep word', 4);
    const markdown = await t.markdown();
    const before = await editorFacts(t);

    // Hover: the styled tooltip opens above the control and the help follows.
    await t.tool('Bold').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('1');
    const boldTip = await tooltipFacts(t.tool('Bold'));
    expect(boldTip.content).toBe('"Bold (Ctrl+B)"');
    // Above the control: away from the help strip and the source.
    expect(parseFloat(boldTip.top)).toBeLessThan(0);
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
    await expect(h.current.locator('.notes-cm-help-shortcut')).toHaveText('Ctrl+B');
    await expect(h.current.locator('.notes-cm-help-description')).toHaveText('Emphasize the selected text. With the cursor or a selection in bold text, remove its bold.');
    await expect(h.current.locator('.notes-cm-help-code')).toHaveText('**text**');
    await expect.poll(h.value).toBe('bold');
    await t.tool('Link').hover();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Link');
    await expect(h.current.locator('.notes-cm-help-code')).toHaveText('[Docs](https://example.com)');
    await t.tool('Insert table').hover();
    // Examples are literal text, never markup.
    const table = await h.current.locator('.notes-cm-help-code').evaluate((node) => ({
      tag: node.tagName, text: node.textContent, children: node.children.length,
    }));
    expect(table).toEqual({ tag: 'PRE', text: '| Name | Role |\n| ---- | ---- |\n| Ada  | Lead |', children: 0 });
    // The edge controls keep their tooltips inside the toolbar.
    await t.tool('Heading').hover();
    await expect(t.tool('Heading')).toHaveClass(/notes-cm-tip--start/);
    await t.tool('Find and replace').hover();
    await expect(t.tool('Find and replace')).toHaveClass(/notes-cm-tip--end/);
    // Leaving the toolbar returns to Markdown basics; nothing resized or moved.
    await t.editor.hover();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Markdown basics');
    expect(await editorFacts(t)).toEqual(before);
    expect(await t.markdown()).toBe(markdown);

    // Keyboard: roving focus and menus update the help; focus leaving restores it.
    await t.title.focus();
    await page.keyboard.press('Tab');
    await expect(t.tool('Heading')).toBeFocused();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Heading');
    await expect.poll(async () => (await tooltipFacts(t.tool('Heading'))).opacity).toBe('1');
    await page.keyboard.press('ArrowRight');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
    await page.keyboard.press('ArrowRight');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Italic');
    await page.keyboard.press('End');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Find and replace');
    await page.keyboard.press('Home');
    await page.keyboard.press('ArrowDown');
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    await expect(headingMenu.getByRole('menuitem', { name: 'Heading 1' })).toBeFocused();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Heading');
    // No tooltip opens over the menu.
    expect((await tooltipFacts(t.tool('Heading'))).display).toBe('none');
    await page.keyboard.press('Escape');
    await expect(headingMenu).toBeHidden();
    await expect(t.tool('Heading')).toBeFocused();
    await expect.poll(async () => (await tooltipFacts(t.tool('Heading'))).display).not.toBe('none');
    // Escape first dismisses the focused control's tooltip, keeping the dialog.
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeVisible();
    await expect.poll(async () => (await tooltipFacts(t.tool('Heading'))).opacity).toBe('0');
    await page.keyboard.press('ArrowRight');
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('1');
    // Activating a control by keyboard runs it; focus returns to the source.
    await page.keyboard.press('Enter');
    await expect.poll(t.markdown).toBe('keep **word**');
    await expect(t.editor).toBeFocused();
    // The help now follows the caret, in the bold it selected (UX-WP01-F5B).
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(markdown);

    // The picker shows any topic without running it.
    await h.choose('task');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Task list');
    await expect(h.current.locator('.notes-cm-help-code')).toHaveText('- [ ] Task\n- [x] Task');
    await t.editor.hover();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Task list');
    await h.choose('general');
    expect(await t.markdown()).toBe(markdown);

    // Collapse and expand: by mouse and keyboard, no submission, and the source,
    // selection and Undo history are untouched; collapsing gives the editor room.
    await freshSource(page, t, 'keep word', 4);
    // After a pause, so the typing is an Undo step of its own.
    await page.waitForTimeout(700);
    await page.keyboard.type('X');
    const typed = await t.markdown();
    // UX-WP01-F6: the strip fits its topic, which the pointer may change, so
    // the editor and the strip are measured together.
    const frame = () => t.dialog.locator('#content-editor').evaluate((host) => Math.round(host.getBoundingClientRect().height
      + host.closest('.notes-editor--codemirror').querySelector('.notes-cm-help-body').getBoundingClientRect().height));
    const expanded = await editorFacts(t);
    const expandedFrame = await frame();
    await h.toggle.click();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.body).toBeHidden();
    await expect(h.toggle).toBeVisible();
    await expect.poll(async () => (await editorFacts(t)).height).toBeGreaterThan(expanded.height + 20);
    // Tooltips still work while help is collapsed.
    await t.tool('Italic').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Italic'))).opacity).toBe('1');
    await h.toggle.focus();
    await page.keyboard.press('Enter');
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await expect(h.body).toBeVisible();
    await page.keyboard.press('Space');
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await page.keyboard.press('Space');
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await expect.poll(frame).toBe(expandedFrame);
    expect(await t.markdown()).toBe(typed);
    // The selection (the caret after the X) and the history are as they were.
    // The Y is typed after another pause longer than CodeMirror's 500 ms
    // grouping delay: the help toggling above can take less than that, and Y
    // typed right after the adjacent X would join the X's Undo step.
    await t.editor.focus();
    await page.waitForTimeout(700);
    await page.keyboard.type('Y');
    await expect.poll(t.markdown).toBe('keep XY');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('keep X');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('keep word');
    expect(t.log.posts).toHaveLength(0);
    await expect(t.dialog).toBeVisible();

    // A collapsed choice lasts for this editor; Escape from the toggle still
    // reaches the dialog (help is no popup), and a new editor starts collapsed:
    // expanding by hand never saved the preference.
    await h.toggle.click();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await t.tool('Bold').hover();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    // With no tooltip showing (a visible one takes the first Escape: UX-WP01-F1).
    await t.editor.hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('0');
    await h.toggle.focus();
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    for (const note of [t.beta, t.alpha, t.beta]) {
      await t.open(note);
      await page.mouse.move(0, 0);
      await expect(page.locator('.notes-cm-help')).toHaveCount(1);
      await expect(page.locator('.notes-cm-toolbar')).toHaveCount(1);
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      await expect(h.keepInput).not.toBeChecked();
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Markdown basics');
      await t.tool('Quote').hover();
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Quote');
      await t.editor.click();
      await page.keyboard.press('Escape');
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.alpha).content).toBe('Alpha body');
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01: narrow, short and long-note layouts keep help, tooltips, menus, Save and Connections usable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const long = Array.from({ length: 150 }, (_, index) => `Line ${index + 1} with **bold** text`).join('\n');
    const longNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Long Page', content: long, projectIds: [t.project.id] });
    const h = help(t);
    const layout = () => t.dialog.locator('.notes-editor--codemirror').evaluate((wrapper) => {
      const frame = wrapper.getBoundingClientRect();
      const inside = (node) => {
        const box = node.getBoundingClientRect();
        return box.width === 0 || (box.left >= frame.left - 0.5 && box.right <= frame.right + 0.5);
      };
      const scroller = wrapper.querySelector('#content-editor').shadowRoot.querySelector('.cm-scroller');
      const current = wrapper.querySelector('.notes-cm-help-topic[data-current]');
      return {
        pageFits: document.documentElement.scrollWidth <= window.innerWidth,
        helpInside: [...wrapper.querySelectorAll('.notes-cm-help-toggle, .notes-cm-help-keep, .notes-cm-help-dropdown summary, .notes-cm-help-topic[data-current] *')].every(inside),
        // No visible help line overflows its own box.
        clippedText: [...(current?.querySelectorAll('p, .notes-cm-help-code') || [])]
          .filter((node) => node.scrollWidth > node.clientWidth + 1).length,
        scrolls: scroller.scrollHeight > scroller.clientHeight,
        editorHeight: wrapper.querySelector('#content-editor').getBoundingClientRect().height,
      };
    });

    for (const viewport of [{ width: 1280, height: 600 }, { width: 390, height: 600 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(longNote);
      await h.expand();
      for (const topic of ['table', 'codeBlock', 'link', 'general']) {
        await h.choose(topic);
        const facts = await layout();
        expect(facts, `${viewport.width}x${viewport.height} ${topic}`).toMatchObject({
          pageFits: true, helpInside: true, clippedText: 0, scrolls: true,
        });
        expect(facts.editorHeight).toBeGreaterThanOrEqual(140);
      }
      expect((await t.dialog.boundingBox()).height).toBeLessThanOrEqual(viewport.height);
      // The long note scrolls inside the editor.
      await t.editor.click();
      await page.keyboard.press('Control+End');
      await expect.poll(() => t.dialog.locator('#content-editor .cm-scroller').evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
      // Menus and the table form still open under the toolbar, inside the page.
      await t.tool('Code block').click();
      const menu = t.dialog.getByRole('menu', { name: 'Code block' });
      await expect(menu).toBeVisible();
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Code block');
      const toolbarBox = await t.toolbar.boundingBox();
      const menuBox = await menu.boundingBox();
      expect(menuBox.y).toBeGreaterThanOrEqual(toolbarBox.y);
      expect(menuBox.x + menuBox.width).toBeLessThanOrEqual(viewport.width);
      await page.keyboard.press('Escape');
      await expect(menu).toBeHidden();
      await t.tool('Insert table').click();
      const tableForm = t.dialog.getByRole('dialog', { name: 'Insert table' });
      await expect(tableForm).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(tableForm).toBeHidden();
      await expect(t.dialog).toBeVisible();
      // Collapsed help still fits and gives the editor its height back.
      const open = await layout();
      await h.toggle.click();
      const collapsed = await layout();
      expect(collapsed).toMatchObject({ pageFits: true, helpInside: true, scrolls: true });
      expect(collapsed.editorHeight).toBeGreaterThan(open.editorHeight);
      // Save and Connections remain reachable.
      await t.dialog.locator('#note-projects-form summary').scrollIntoViewIfNeeded();
      await expect(t.dialog.locator('#note-projects-form summary')).toBeInViewport();
      await t.save.scrollIntoViewIfNeeded();
      await expect(t.save).toBeInViewport();
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test.describe('UX-WP01 on a touch screen', () => {
  test.use({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 760 } });

  test('UX-WP01: touch reads each control’s help in the strip, and one tap still formats', async ({ page }) => {
    const violations = await collectPolicyViolations(page);
    await withProject(page, async (t) => {
      await t.visit();
      // Opened by a tap: no mouse rests over the toolbar.
      await t.edit(t.alpha).tap();
      await expect(t.dialog).toBeVisible();
      await expect(t.editor).toBeVisible();
      const h = help(t);
      expect(await page.evaluate(() => matchMedia('(hover: none)').matches)).toBe(true);
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      await h.toggle.tap();
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Markdown basics');
      // Reading help applies nothing.
      await h.choose('bold', { tap: true });
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
      await expect(h.current.locator('.notes-cm-help-code')).toHaveText('**text**');
      expect(await t.markdown()).toBe('Alpha body');
      await expect(t.tool('Undo')).toBeDisabled();
      // One tap formats, leaves no tooltip behind, and keeps the chosen topic.
      await freshSource(page, t, 'a word', 4);
      await t.tool('Bold').tap();
      await expect.poll(t.markdown).toBe('a **word**');
      expect((await tooltipFacts(t.tool('Bold'))).opacity).toBe('0');
      await t.tool('Italic').tap();
      await expect.poll(t.markdown).toBe('a ***word***');
      await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
      await h.toggle.tap();
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      await expect(h.body).toBeHidden();
      await h.toggle.tap();
      await expect(h.body).toBeVisible();
      expect(await t.markdown()).toBe('a ***word***');
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
      await t.close.click();
      await t.confirmation.getByRole('button', { name: 'Discard' }).click();
      await expect(t.dialog).toBeHidden();
      expect(t.log.posts).toHaveLength(0);
      expect(await violations()).toEqual([]);
    });
  });
});

// UX-WP01-F1: one styled tooltip at a time, Escape dismissing a hover-only
// tooltip from the source, placement inside the dialog's visible scroll area,
// and accurate Link help.
const visibleTips = (t) => t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => buttons
  .filter((button) => {
    const tip = getComputedStyle(button, '::after');
    return tip.display !== 'none' && parseFloat(tip.opacity) > 0;
  })
  .map((button) => button.getAttribute('aria-label')));

// The source's text, its focus and the selection CodeMirror keeps in the
// shadow root's DOM while focused.
const sourceState = async (t) => ({
  doc: await t.markdown(),
  ...await t.dialog.locator('#content-editor').evaluate((host) => {
    const root = host.shadowRoot;
    const selection = root.getSelection();
    return {
      focused: root.activeElement === root.querySelector('.cm-content'),
      selected: selection.toString(),
      collapsed: selection.isCollapsed,
      anchor: [selection.anchorNode?.textContent, selection.anchorOffset],
      focus: [selection.focusNode?.textContent, selection.focusOffset],
    };
  }),
});

test('UX-WP01-F1: Escape from the source dismisses a hover-only tooltip, keeping a clean or dirty dialog, focus, selection and history', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();

    // Clean note: a selection in the source, the pointer resting on Bold.
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    await t.editor.click();
    await page.keyboard.press('End');
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('Shift+ArrowLeft');
    const clean = await sourceState(t);
    expect(clean).toMatchObject({ doc: 'Alpha body', selected: 'body', collapsed: false, focused: true });
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await page.keyboard.press('Escape');
    // Only the tooltip goes: no close, no guard, and CodeMirror never saw the
    // Escape (its selection would have collapsed).
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(t.editor).toBeFocused();
    expect(await sourceState(t)).toEqual(clean);
    await expect(t.tool('Undo')).toBeDisabled();
    // The pointer still resting on (and moving within) Bold does not bring it back.
    const bold = await t.tool('Bold').boundingBox();
    await page.mouse.move(bold.x + bold.width / 2 + 3, bold.y + bold.height / 2 + 2);
    await page.waitForTimeout(300);
    expect(await visibleTips(t)).toEqual([]);
    // A new hover does.
    await t.tool('Italic').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Italic']);
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    // With no tooltip left, the next Escape is the dialog's: the clean note closes.
    await page.keyboard.press('End');
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    await expect(t.edit(t.alpha)).toBeFocused();

    // Dirty note: the same Escape keeps the draft and its history, and opens no guard.
    await t.open(t.beta);
    await page.mouse.move(0, 0);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    const baseline = await t.markdown();
    await page.keyboard.type(' draft');
    const dirty = await sourceState(t);
    expect(dirty).toMatchObject({ doc: `${baseline} draft`, collapsed: true, focused: true });
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(t.editor).toBeFocused();
    expect(await sourceState(t)).toEqual(dirty);
    // The next Escape reaches the dialog's unsaved-changes guard.
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.dialog).toBeVisible();
    // The typing is still one Undo step, undone back to the saved text.
    await t.editor.focus();
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(baseline);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(`${baseline} draft`);

    // Higher-priority Escapes keep their place with a tooltip showing: an open
    // menu, the table form, then the source's search, each close alone.
    await t.tool('Heading').hover();
    await t.tool('Heading').click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    await expect(headingMenu).toBeVisible();
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await page.keyboard.press('Escape');
    await expect(headingMenu).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await t.tool('Insert table').hover();
    await t.tool('Insert table').click();
    const tableForm = t.dialog.getByRole('dialog', { name: 'Insert table' });
    await expect(tableForm).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(tableForm).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await page.keyboard.press('Control+f');
    const search = t.dialog.locator('#content-editor .cm-search');
    await expect(search).toBeVisible();
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await page.keyboard.press('Escape');
    await expect(search).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(t.editor).toBeFocused();
    // Then the tooltip, then the dialog's guard.
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.confirmation).toBeHidden();
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();

    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.beta).content).toBe(baseline);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F1: keyboard focus and pointer hover show one tooltip, the most recent', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    const h = help(t);

    await t.title.focus();
    await page.keyboard.press('Tab');
    await expect(t.tool('Heading')).toBeFocused();
    await expect.poll(() => visibleTips(t)).toEqual(['Heading']);
    // Hovering Bold moves the one tooltip (and the help) to Bold; focus stays.
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await expect(t.tool('Heading')).toBeFocused();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
    // Leaving the toolbar returns it to the focused control.
    await t.editor.hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Heading']);
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Heading');
    // A newer keyboard move wins over a resting pointer, and a newer hover over focus.
    await t.tool('Italic').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Italic']);
    await page.keyboard.press('ArrowRight');
    await expect(t.tool('Bold')).toBeFocused();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await t.tool('Quote').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Quote']);
    // Escape dismisses the one shown; neither control's tooltip comes back by itself.
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.dialog).toBeVisible();
    await expect(t.tool('Bold')).toBeFocused();
    await t.editor.hover();
    await page.waitForTimeout(300);
    expect(await visibleTips(t)).toEqual([]);
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => visibleTips(t)).toEqual(['Italic']);
    // The focus indicator stays on the focused control while another is hovered.
    await t.tool('Link').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Link']);
    expect(await t.tool('Italic').evaluate((node) => node.matches(':focus-visible'))).toBe(true);
    // An open menu shows none.
    await page.keyboard.press('Home');
    await page.keyboard.press('ArrowDown');
    await expect(t.dialog.getByRole('menu', { name: 'Heading' })).toBeVisible();
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await page.keyboard.press('Escape');
    await expect(t.tool('Heading')).toBeFocused();
    await expect.poll(() => visibleTips(t)).toEqual(['Heading']);

    // Nothing was edited, dirtied or submitted.
    expect(await t.markdown()).toBe('Alpha body');
    await expect(t.tool('Undo')).toBeDisabled();
    await t.editor.click();
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F1: at 390 x 600, a tooltip on a toolbar row scrolled to the dialog’s edge stays visible and off the source', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await page.setViewportSize({ width: 390, height: 600 });
    await t.visit();
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    const h = help(t);

    // Scrolls the dialog's scrolling body until the toolbar's first row is at
    // the top of its visible area, as in the review.
    const scrollToolbarToEdge = () => t.toolbar.evaluate((toolbar) => {
      let scroller = toolbar.parentElement;
      while (scroller && !(scroller.scrollHeight > scroller.clientHeight && /auto|scroll/.test(getComputedStyle(scroller).overflowY))) {
        scroller = scroller.parentElement;
      }
      if (!scroller) return null;
      const edge = scroller.getBoundingClientRect().top + scroller.clientTop;
      scroller.scrollTop += toolbar.getBoundingClientRect().top - edge;
      return { gap: toolbar.getBoundingClientRect().top - edge, scrolled: scroller.scrollTop };
    });
    // Where a control's tooltip is drawn, against the visible area and the source.
    const tipGeometry = (name) => t.tool(name).evaluate((button) => {
      let scroller = button.parentElement;
      while (scroller && !(scroller.scrollHeight > scroller.clientHeight && /auto|scroll/.test(getComputedStyle(scroller).overflowY))) {
        scroller = scroller.parentElement;
      }
      const area = scroller.getBoundingClientRect();
      const box = button.getBoundingClientRect();
      const tip = getComputedStyle(button, '::after');
      const shift = new DOMMatrix(tip.transform);
      const top = box.top + parseFloat(tip.top) + shift.m42;
      const left = box.left + parseFloat(tip.left) + shift.m41;
      const host = button.closest('.notes-editor--codemirror').querySelector('#content-editor').getBoundingClientRect();
      return {
        opacity: tip.opacity,
        buttonTop: box.top - (area.top + scroller.clientTop),
        tip: { top, left, bottom: top + parseFloat(tip.height), right: left + parseFloat(tip.width) },
        visible: {
          top: Math.max(0, area.top + scroller.clientTop),
          bottom: Math.min(innerHeight, area.top + scroller.clientTop + scroller.clientHeight),
          left: 0,
          right: document.documentElement.clientWidth,
        },
        sourceTop: host.top,
      };
    });

    await h.expand();
    for (const expanded of [true, false]) {
      await expect(h.toggle).toHaveAttribute('aria-expanded', String(expanded));
      const scroll = await scrollToolbarToEdge();
      expect(scroll, 'the dialog body scrolls').not.toBeNull();
      expect(scroll.scrolled).toBeGreaterThan(0);
      expect(Math.abs(scroll.gap)).toBeLessThanOrEqual(1);
      for (const name of ['Bold', 'Heading', 'Find and replace']) {
        // A fresh hover from outside the toolbar.
        await page.mouse.move(195, 590);
        await t.tool(name).hover();
        await expect.poll(() => visibleTips(t)).toEqual([name]);
        await expect.poll(async () => (await tipGeometry(name)).opacity).toBe('1');
        const facts = await tipGeometry(name);
        const label = `${name}, help ${expanded ? 'expanded' : 'collapsed'}`;
        expect(facts.tip.top, label).toBeGreaterThanOrEqual(facts.visible.top - 0.5);
        expect(facts.tip.bottom, label).toBeLessThanOrEqual(facts.visible.bottom + 0.5);
        expect(facts.tip.left, label).toBeGreaterThanOrEqual(facts.visible.left - 0.5);
        expect(facts.tip.right, label).toBeLessThanOrEqual(facts.visible.right + 0.5);
        // Never over the Markdown source.
        expect(facts.tip.bottom, label).toBeLessThanOrEqual(facts.sourceTop + 0.5);
      }
      // The first row really sits at the edge: there is no room above it.
      expect((await tipGeometry('Bold')).buttonTop).toBeLessThan(40);
      if (expanded) {
        await h.toggle.click();
        await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      }
    }

    // Scrolled back to the top, the tooltip opens above its control again.
    await t.toolbar.evaluate((toolbar) => toolbar.scrollIntoView({ block: 'center' }));
    await page.mouse.move(195, 590);
    await t.tool('Bold').hover();
    await expect.poll(async () => (await tipGeometry('Bold')).opacity).toBe('1');
    expect(parseFloat((await tooltipFacts(t.tool('Bold'))).top)).toBeLessThan(0);
    await expect(t.tool('Bold')).not.toHaveClass(/notes-cm-tip--(below|side)/);

    expect(await t.markdown()).toBe('Alpha body');
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F1: Link help describes both insertions, as Link performs them, without growing the strip', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    const h = help(t);
    await h.expand();
    await page.mouse.move(0, 0);
    const description = 'Select text to create a link and enter its destination. Select a URL to create a link and enter its display text. With the cursor in a link, select its destination to replace it.';

    await t.tool('Link').hover();
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Link');
    await expect(h.current.locator('.notes-cm-help-shortcut')).toHaveText('Ctrl+K');
    await expect(h.current.locator('.notes-cm-help-description')).toHaveText(description);
    await expect(h.current.locator('.notes-cm-help-code')).toHaveText('[Docs](https://example.com)');
    await expect(t.tool('Link')).toHaveAccessibleDescription(`${description} Markdown: [Docs](https://example.com)`);
    await expect(t.tool('Link')).toHaveAttribute('data-tooltip', 'Link (Ctrl+K)');

    // Both behaviours the help describes.
    await freshSource(page, t, 'see site', 4);
    await t.tool('Link').click();
    await expect.poll(t.markdown).toBe('see [site](https://)');
    await page.keyboard.type('https://example.com/a');
    await expect.poll(t.markdown).toBe('see [site](https://example.com/a)');
    await freshSource(page, t, 'https://example.com', 'https://example.com'.length);
    await page.keyboard.press('Control+k');
    await expect.poll(t.markdown).toBe('[link text](https://example.com)');
    await page.keyboard.type('Docs');
    await expect.poll(t.markdown).toBe('[Docs](https://example.com)');

    // The strip fits Link's description (UX-WP01-F6: it may differ in height
    // from another topic's) and the editor's frame still ends where it did,
    // wide and narrow.
    for (const viewport of [{ width: 1280, height: 720 }, { width: 390, height: 600 }]) {
      await page.setViewportSize(viewport);
      await page.mouse.move(0, 0);
      await h.choose('general');
      const before = await editorFacts(t);
      await h.choose('link');
      await expect(h.current.locator('.notes-cm-help-description')).toHaveText(description);
      const after = await editorFacts(t);
      expect(Math.abs(after.top + after.height - (before.top + before.height))).toBeLessThanOrEqual(0.5);
      const clipped = await h.current.locator('p, .notes-cm-help-code').evaluateAll((nodes) => nodes
        .filter((node) => node.scrollWidth > node.clientWidth + 1).length);
      expect(clipped).toBe(0);
    }

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.alpha).content).toBe('Alpha body');
    expect(await violations()).toEqual([]);
  });
});

// UX-WP01-F5A: a compact full-width help layout, CreatorCrate's styled topic
// dropdown, and a browser-local "Keep help open" preference that only decides
// whether a newly opened editor starts expanded. None of it edits, dirties or
// submits the note.
const KEEP_HELP_OPEN_KEY = 'creatorcrate:notes-editor:v1:keep-help-open';
const keptPreference = (page) => page.evaluate((key) => localStorage.getItem(key), KEEP_HELP_OPEN_KEY);
const formFields = (t) => t.dialog.locator('#note-form').evaluate((form) => [...new FormData(form).keys()]);

test('UX-WP01-F5A: Keep open is remembered for new editors, independently of expanding or collapsing one', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    const reopen = async () => {
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      await t.open(t.alpha);
    };
    await t.visit();
    await t.open(t.alpha);
    const fields = await formFields(t);

    // No saved preference: collapsed and unchecked; Keep open shows only
    // while the help is expanded (UX-WP01-F6).
    expect(await keptPreference(page)).toBeNull();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.body).toBeHidden();
    await expect(h.keepInput).toBeHidden();
    await expect(h.keepInput).not.toBeChecked();
    // Neither control joins the Notes form.
    expect(await h.keepInput.evaluate((input) => [input.form, input.name])).toEqual([null, '']);

    // Expanding by hand changes no preference: the next editor starts collapsed.
    await h.toggle.click();
    await expect(h.body).toBeVisible();
    await expect(h.keep).toBeVisible();
    await expect(h.keep).toHaveAccessibleName('Keep open');
    expect(await keptPreference(page)).toBeNull();
    await expect(h.keep).not.toBeChecked();
    await reopen();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.keepInput).toBeHidden();

    // Checking it is stored at once, and changes nothing about the note.
    await h.expand();
    await h.keep.check();
    expect(await keptPreference(page)).toBe('1');
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    expect(await t.markdown()).toBe('Alpha body');
    await expect(t.tool('Undo')).toBeDisabled();
    expect(await formFields(t)).toEqual(fields);
    // Still clean: closing asks nothing.
    await t.close.click();
    await expect(t.confirmation).toBeHidden();
    await expect(t.dialog).toBeHidden();

    // Checked: new editors start expanded; collapsing one by hand keeps it checked.
    await t.open(t.alpha);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await expect(h.body).toBeVisible();
    await expect(h.keep).toBeChecked();
    await h.toggle.click();
    await expect(h.body).toBeHidden();
    await expect(h.keepInput).toBeHidden();
    await expect(h.keepInput).toBeChecked();
    expect(await keptPreference(page)).toBe('1');
    // Expanding again restores it, still checked.
    await h.toggle.click();
    await expect(h.keep).toBeVisible();
    await expect(h.keep).toBeChecked();
    await reopen();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');

    // It survives a new page load (the same browser profile).
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.visit();
    await t.open(t.beta);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await expect(h.keep).toBeChecked();

    // Unchecked again: stored at once, and the next editor starts collapsed.
    await h.keep.uncheck();
    expect(await keptPreference(page)).toBeNull();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    expect(await formFields(t)).toEqual(fields);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.open(t.alpha);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');

    // A malformed stored value is the unchecked default.
    await page.evaluate((key) => localStorage.setItem(key, 'true'), KEEP_HELP_OPEN_KEY);
    await reopen();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.keepInput).not.toBeChecked();

    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.alpha).content).toBe('Alpha body');
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F5A: with storage unavailable, help starts collapsed and every control still works', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'localStorage', { configurable: true, get() { throw new DOMException('denied', 'SecurityError'); } });
  });
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    await t.visit();
    await t.open(t.alpha);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.keepInput).not.toBeChecked();
    // Checking it cannot be stored, but nothing fails and the disclosure still works.
    await h.toggle.click();
    await expect(h.body).toBeVisible();
    await h.keep.check();
    await expect(h.keep).toBeChecked();
    await h.choose('bold');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Bold');
    expect(await t.markdown()).toBe('Alpha body');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.open(t.alpha);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F5A: the topic picker is CreatorCrate’s dropdown, by mouse and keyboard, and never edits, submits or closes the note', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    await t.visit();
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    const fields = await formFields(t);
    await h.expand();

    // The shared dropdown, not a native select, with every topic.
    await expect(h.strip.locator('select')).toHaveCount(0);
    await expect(h.dropdown).toHaveClass(/\bcc-dropdown\b/);
    await expect(h.dropdown).toHaveClass(/\basset-filter-multiselect\b/);
    await expect(h.trigger).toHaveAttribute('aria-expanded', 'false');
    await expect(h.trigger).toHaveAccessibleName('Help topic: Markdown basics');
    await expect(h.trigger).not.toHaveAttribute('title');
    await expect(h.trigger).toContainText('Topic:');
    // Every topic exactly once, in order, by its id (stated here, never read
    // from the editor's own table): none missing, repeated, renamed or extra.
    const topics = [
      'general', 'heading', 'bold', 'italic', 'strikethrough', 'quote', 'bullet', 'ordered', 'task', 'link', 'code',
      'codeBlock', 'rule', 'table', 'tableEdit', 'tabKey', 'undo', 'redo', 'outline', 'gotoLine', 'search',
    ];
    expect(topics).toHaveLength(21);
    expect(new Set(topics).size).toBe(21);
    await expect(h.panel.locator('input[type="radio"]')).toHaveCount(topics.length);
    expect(await h.panel.locator('input[type="radio"]').evaluateAll((inputs) => inputs.map((input) => input.value))).toEqual(topics);
    expect(await h.dropdown.locator('input').evaluateAll((inputs) => inputs.every((input) => input.form === null))).toBe(true);
    expect(await formFields(t)).toEqual(fields);

    // Mouse: opens styled, selects, closes.
    await h.trigger.click();
    await expect(h.dropdown).toHaveAttribute('open', '');
    await expect(h.trigger).toHaveAttribute('aria-expanded', 'true');
    await expect(h.panel).toBeVisible();
    const panelStyle = await h.panel.evaluate((panel) => ({
      position: getComputedStyle(panel).position, radius: getComputedStyle(panel).borderRadius,
    }));
    // Inside the dialog's scrolling body it is the shared fixed overlay.
    expect(panelStyle.position).toBe('fixed');
    expect(panelStyle.radius).not.toBe('0px');
    await h.option('link').click();
    await page.mouse.move(0, 0);
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Link');
    await expect(h.trigger).toHaveAccessibleName('Help topic: Link');
    await expect(h.trigger).toBeFocused();
    await expect(h.trigger).not.toHaveAttribute('title');

    // Outside click dismisses it; the dialog stays.
    await h.trigger.click();
    await expect(h.dropdown).toHaveAttribute('open', '');
    await t.title.click();
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expect(t.dialog).toBeVisible();

    // Keyboard: Enter opens, Tab reaches the selected topic, an arrow selects
    // the next one and closes, back on the trigger.
    await h.trigger.focus();
    await page.keyboard.press('Enter');
    await expect(h.dropdown).toHaveAttribute('open', '');
    await page.keyboard.press('Tab');
    await expect(h.panel.locator('input[value="link"]')).toBeFocused();
    expect(await h.panel.locator('input[value="link"]').evaluate((input) => input.matches(':focus-visible'))).toBe(true);
    await page.keyboard.press('ArrowDown');
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Inline code');
    await expect(h.trigger).toBeFocused();
    expect(await h.trigger.evaluate((node) => node.matches(':focus-visible'))).toBe(true);

    // Escape closes only the dropdown, never the note.
    await page.keyboard.press('Enter');
    await expect(h.dropdown).toHaveAttribute('open', '');
    await page.keyboard.press('Escape');
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(h.trigger).toBeFocused();

    // A dropdown left open is dismissed with its dialog, and the next editor's
    // picker starts closed (the earlier one is destroyed with its editor).
    await h.trigger.click();
    await expect(h.dropdown).toHaveAttribute('open', '');

    // Nothing was edited, recorded in history, dirtied or submitted.
    expect(await t.markdown()).toBe('Alpha body');
    await expect(t.tool('Undo')).toBeDisabled();
    expect(await formFields(t)).toEqual(fields);
    await t.close.click();
    await expect(t.confirmation).toBeHidden();
    await expect(t.dialog).toBeHidden();
    await expect(page.locator('.notes-cm-help-dropdown[open]')).toHaveCount(0);
    await t.open(t.beta);
    await expect(page.locator('.notes-cm-help-dropdown')).toHaveCount(1);
    await expect(page.locator('.notes-cm-help-dropdown[open], [data-cc-dropdown-overlay]')).toHaveCount(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F5A: the help stacks full-width rows, compact at every width, fits each topic, and collapsing returns its height', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    const facts = () => h.strip.evaluate((strip) => {
      const box = (node) => node.getBoundingClientRect();
      const body = strip.querySelector('.notes-cm-help-body');
      const current = strip.querySelector('.notes-cm-help-topic[data-current]');
      const part = (selector) => current.querySelector(selector);
      const content = box(body).width - parseFloat(getComputedStyle(body).paddingLeft) - parseFloat(getComputedStyle(body).paddingRight);
      return {
        strip: box(strip),
        content,
        heading: box(part('.notes-cm-help-heading')),
        description: box(part('.notes-cm-help-description')),
        example: part('.notes-cm-help-example') ? box(part('.notes-cm-help-example')) : null,
        picker: box(strip.querySelector('.notes-cm-help-dropdown summary')),
        keep: box(strip.querySelector('.notes-cm-help-keep')),
        toggle: box(strip.querySelector('.notes-cm-help-toggle')),
        // Where the body's content ends, and where this topic's content ends.
        bodyEnd: box(body).bottom - parseFloat(getComputedStyle(body).paddingBottom),
        topicEnd: Math.max(box(strip.querySelector('.notes-cm-help-dropdown summary')).bottom, ...[...current.children].map((child) => box(child).bottom)),
        pageFits: document.documentElement.scrollWidth <= innerWidth,
        clipped: [...current.querySelectorAll('p, .notes-cm-help-code')].filter((node) => node.scrollWidth > node.clientWidth + 1).length,
      };
    });

    for (const viewport of [{ width: 1280, height: 900 }, { width: 900, height: 800 }, { width: 1280, height: 600 }, { width: 390, height: 844 }, { width: 390, height: 600 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(t.alpha);
      await page.mouse.move(0, 0);
      const collapsedEditor = await editorFacts(t);
      const collapsed = await facts();
      // The header alone: the disclosure, one compact row (UX-WP01-F6: Keep
      // open is hidden while collapsed).
      expect(collapsed.strip.height, label).toBeLessThanOrEqual(32);
      expect(collapsed.keep.width, label).toBe(0);
      await h.expand();
      const opened = await facts();
      // Keep open sits on the disclosure's row, at its end.
      expect(Math.abs(opened.keep.top + opened.keep.height / 2 - (opened.toggle.top + opened.toggle.height / 2)), label).toBeLessThanOrEqual(2);
      expect(opened.keep.right, label).toBeLessThanOrEqual(opened.strip.right + 0.5);
      const heights = new Map();
      const editorBottoms = new Set();
      for (const topic of ['general', 'bold', 'link', 'table', 'codeBlock']) {
        await h.choose(topic);
        const f = await facts();
        const at = `${label} ${topic}`;
        expect(f.pageFits, at).toBe(true);
        expect(f.clipped, at).toBe(0);
        // Rows: the heading (beside or under the picker), then the description
        // and example across the full width, never side by side.
        expect(f.description.top, at).toBeGreaterThanOrEqual(f.heading.bottom - 0.5);
        expect(f.description.width, at).toBeGreaterThanOrEqual(f.content - 1);
        expect(f.example.top, at).toBeGreaterThanOrEqual(f.description.bottom - 0.5);
        expect(f.example.width, at).toBeGreaterThanOrEqual(f.content - 1);
        // UX-WP01-F5A-F1: the parts sit close together, with no room kept for
        // another topic's longer description between them.
        expect(f.description.top - f.heading.bottom, at).toBeLessThanOrEqual(4);
        expect(f.example.top - f.description.bottom, at).toBeLessThanOrEqual(4);
        // UX-WP01-F6: the strip fits the topic shown, with no room kept for
        // a taller one.
        expect(f.bodyEnd - f.topicEnd, at).toBeLessThanOrEqual(1);
        expect(f.picker.right, at).toBeLessThanOrEqual(f.strip.right + 0.5);
        expect(f.picker.height, at).toBeLessThanOrEqual(30);
        if (viewport.width > 600) {
          // Wide: the picker shares the heading's row, at its end.
          expect(f.picker.top, at).toBeLessThan(f.heading.bottom);
          expect(f.picker.right, at).toBeGreaterThan(f.strip.right - 20);
        }
        heights.set(topic, Math.round(f.strip.height));
        expect(f.strip.height, at).toBeLessThanOrEqual(viewport.width > 600 ? 145 : 215);
        // Writing room remains; the editor gives or takes the strip's change,
        // so the frame's end (and what follows it) stays put.
        const editor = await editorFacts(t);
        expect(editor.height, at).toBeGreaterThanOrEqual(140);
        editorBottoms.add(Math.round(editor.top + editor.height));
      }
      // A short topic is shorter than the longest.
      expect(heights.get('bold'), label).toBeLessThan(heights.get('codeBlock'));
      expect(editorBottoms.size, label).toBe(1);
      // Collapsing gives the editor its height back.
      await h.toggle.click();
      await expect.poll(async () => (await editorFacts(t)).height, label).toBe(collapsedEditor.height);
      await t.save.scrollIntoViewIfNeeded();
      await expect(t.save).toBeInViewport();
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// UX-WP01-F2: Escape during an IME composition belongs to the composition, and
// one toolbar tooltip hands off to the next without both ever showing.

// Records each Escape keydown as the editor and the dialog see it: on
// CodeMirror's content (after its own handlers), on the host (after the
// editor's, before anything above it) and on the dialog, and the compositions.
const watchCompositionEscape = (t) => t.dialog.locator('#content-editor').evaluate((host) => {
  const log = { keys: [], compositions: [] };
  window.__imeEscape = log;
  const content = host.shadowRoot.querySelector('.cm-content');
  const at = (where) => (event) => {
    if (event.key !== 'Escape') return;
    log.keys.push({ where, trusted: event.isTrusted, composing: event.isComposing, prevented: event.defaultPrevented });
  };
  content.addEventListener('keydown', at('content'));
  host.addEventListener('keydown', at('host'));
  const dialog = host.closest('dialog');
  dialog.addEventListener('keydown', at('dialog'));
  dialog.addEventListener('cancel', (event) => log.keys.push({ where: 'cancel', cancelable: event.cancelable }));
  for (const type of ['compositionstart', 'compositionend']) {
    content.addEventListener(type, (event) => log.compositions.push(`${type}:${event.data}`));
  }
  // Each change to the dialog's close policy, by the value it replaced (null:
  // absent); with the current value, that is the whole sequence of states.
  log.policy = [];
  new MutationObserver((records) => records.forEach((record) => log.policy.push(record.oldValue))).observe(dialog, { attributes: true, attributeFilter: ['closedby'], attributeOldValue: true });
});
const compositionLog = (page) => page.evaluate(() => ({
  keys: window.__imeEscape.keys.splice(0),
  compositions: window.__imeEscape.compositions.splice(0),
  policy: window.__imeEscape.policy.splice(0),
}));

test('UX-WP01-F2: Escape during an IME composition reaches the composition, not the dialog, with or without a tooltip', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    const cdp = await page.context().newCDPSession(page);
    // Chromium's own composition, as an IME drives it: marked text in the source.
    const compose = (text) => cdp.send('Input.imeSetComposition', { text, selectionStart: text.length, selectionEnd: text.length });

    // Clean note, a hover tooltip showing: Escape mid-composition closes nothing.
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    await watchCompositionEscape(t);
    await t.editor.click();
    await page.keyboard.press('End');
    await compose('に');
    await compose('にほ');
    await expect.poll(t.markdown).toBe('Alpha bodyにほ');
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await page.keyboard.press('Escape');
    await page.waitForTimeout(200);
    let log = await compositionLog(page);
    // A trusted, composing keydown the editor received undefaulted (native
    // cancellation stays the IME's), which never reached the dialog.
    expect(log.keys).toEqual([
      { where: 'content', trusted: true, composing: true, prevented: false },
      { where: 'host', trusted: true, composing: true, prevented: false },
    ]);
    expect(log.compositions).toEqual(['compositionstart:']);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(t.editor).toBeFocused();
    await expect.poll(t.markdown).toBe('Alpha bodyにほ');
    // The tooltip handler left it alone.
    expect(await visibleTips(t)).toEqual(['Bold']);
    // The IME cancels the composition: its text goes, nothing was typed.
    await compose('');
    await expect.poll(t.markdown).toBe('Alpha body');
    expect((await compositionLog(page)).compositions).toEqual(['compositionend:']);
    // Composition over, Escape is ordinary again: first the tooltip, then the dialog.
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.dialog).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    log = await compositionLog(page);
    expect(log.keys.map(({ where, composing }) => `${where}:${composing}`))
      .toEqual(['content:false', 'host:false', 'dialog:false']);

    // Dirty note, no tooltip: Escape mid-composition opens no guard.
    await t.open(t.beta);
    await page.mouse.move(0, 0);
    await watchCompositionEscape(t);
    await t.type(' draft');
    const draft = await t.markdown();
    await compose('か');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await page.keyboard.press('Escape');
    await page.waitForTimeout(200);
    log = await compositionLog(page);
    expect(log.keys).toEqual([
      { where: 'content', trusted: true, composing: true, prevented: false },
      { where: 'host', trusted: true, composing: true, prevented: false },
    ]);
    expect(log.compositions).toEqual(['compositionstart:']);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    // The composition then commits as typed text and ends.
    await cdp.send('Input.insertText', { text: '漢' });
    await expect.poll(t.markdown).toBe(`${draft}漢`);
    expect((await compositionLog(page)).compositions).toEqual(['compositionend:漢']);
    // The next Escape reaches the dialog's unsaved-changes guard.
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();

    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.beta).content).toBe('Beta body');
    expect(await violations()).toEqual([]);
  });
});

// UX-WP01-F3: repeated Escape during one IME composition. Chromium makes the
// first Escape's close request cancelable and, with no user activation since,
// the next one not: a cancel listener cannot hold the second, which closed a
// dirty dialog with no discard guard. Two trusted keydowns ~80 ms apart, with
// no page evaluation or activation between them, reproduce that.
const twoComposingEscapes = async (page) => {
  await page.keyboard.press('Escape');
  await page.waitForTimeout(80);
  await page.keyboard.press('Escape');
  await page.waitForTimeout(200);
};
const composingEscapeKeys = [
  { where: 'content', trusted: true, composing: true, prevented: false },
  { where: 'host', trusted: true, composing: true, prevented: false },
  { where: 'content', trusted: true, composing: true, prevented: false },
  { where: 'host', trusted: true, composing: true, prevented: false },
];
const closePolicy = (t) => t.dialog.evaluate((dialog) => (dialog.hasAttribute('closedby') ? dialog.getAttribute('closedby') : null));

test('UX-WP01-F3: repeated Escape in one composition never closes a dirty dialog; the close policy comes back each time', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    const cdp = await page.context().newCDPSession(page);
    const compose = (text) => cdp.send('Input.imeSetComposition', { text, selectionStart: text.length, selectionEnd: text.length });

    // Dirty note, no tooltip, the dialog's own (absent) close policy.
    await t.open(t.beta);
    await page.mouse.move(0, 0);
    await watchCompositionEscape(t);
    await t.type(' draft');
    const draft = await t.markdown();
    await compose('か');
    await compose('かん');
    await expect.poll(t.markdown).toBe(`${draft}かん`);
    expect(await closePolicy(t)).toBe(null);
    await twoComposingEscapes(page);
    let log = await compositionLog(page);
    // Both reached the editor undefaulted and went no further: no close
    // request at all (no cancel, no close), so no guard and no close.
    expect(log.keys).toEqual(composingEscapeKeys);
    expect(log.compositions).toEqual(['compositionstart:']);
    // Each Escape closed the policy for its own task, then gave back exactly
    // what was there: absent → none → absent, twice.
    expect(log.policy).toEqual([null, 'none', null, 'none']);
    expect(await closePolicy(t)).toBe(null);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await expect(t.editor).toBeFocused();
    await expect.poll(t.markdown).toBe(`${draft}かん`);
    // The composition commits and ends; the text is the draft's.
    await cdp.send('Input.insertText', { text: '漢' });
    await expect.poll(t.markdown).toBe(`${draft}漢`);
    expect((await compositionLog(page)).compositions).toEqual(['compositionend:漢']);
    // Ordinary Escape reaches the unsaved-changes guard; keeping the draft
    // keeps the dialog and its policy as they were.
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.confirmation).toBeHidden();
    await expect(t.dialog).toBeVisible();
    expect(await closePolicy(t)).toBe(null);
    await expect.poll(t.markdown).toBe(`${draft}漢`);
    log = await compositionLog(page);
    expect(log.keys.map(({ where, composing }) => `${where}:${composing}`))
      .toEqual(['content:false', 'host:false', 'dialog:false']);
    expect(log.policy).toEqual([]);
    // The explicit Close still asks, and Discard still discards.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();

    // Dirty note, a hover tooltip showing, a close policy of the page's own:
    // the same repeated Escape leaves the tooltip, the draft and the policy.
    await t.open(t.alpha);
    await page.mouse.move(0, 0);
    await watchCompositionEscape(t);
    await t.type(' more');
    const second = await t.markdown();
    await t.dialog.evaluate((dialog) => dialog.setAttribute('closedby', 'closerequest'));
    await compositionLog(page);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await compose('に');
    await t.tool('Bold').hover();
    await expect.poll(() => visibleTips(t)).toEqual(['Bold']);
    await twoComposingEscapes(page);
    log = await compositionLog(page);
    expect(log.keys).toEqual(composingEscapeKeys);
    expect(log.policy).toEqual(['closerequest', 'none', 'closerequest', 'none']);
    expect(await closePolicy(t)).toBe('closerequest');
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    expect(await visibleTips(t)).toEqual(['Bold']);
    await expect.poll(t.markdown).toBe(`${second}に`);
    // The IME cancels the composition: its text goes, the draft stays.
    await compose('');
    await expect.poll(t.markdown).toBe(second);
    expect((await compositionLog(page)).compositions).toEqual(['compositionend:']);
    // Ordinary Escape: the tooltip first, then the guard.
    await page.keyboard.press('Escape');
    await expect.poll(() => visibleTips(t)).toEqual([]);
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    await page.keyboard.press('Escape');
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    log = await compositionLog(page);
    expect(log.keys.map(({ where, composing }) => `${where}:${composing}`))
      .toEqual(['content:false', 'host:false', 'dialog:false']);
    expect(log.policy).toEqual([]);

    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(t.alpha).content).toBe('Alpha body');
    expect(t.saved(t.beta).content).toBe('Beta body');
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F3: overlapping composing Escapes and editor destruction leave no stale timer or altered close policy', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    // Supplementary to the trusted cases above: two composing keydowns in one
    // task (as no input device sends them), then one with the editor released
    // before its restoration is due.
    const facts = await t.dialog.evaluate(async (dialog) => {
      const host = dialog.querySelector('#content-editor');
      const escape = () => host.shadowRoot.querySelector('.cm-content').dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Escape', isComposing: true, bubbles: true, composed: true, cancelable: true,
      }));
      const policy = () => (dialog.hasAttribute('closedby') ? dialog.getAttribute('closedby') : null);
      const tick = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));
      const out = {};
      dialog.setAttribute('closedby', '');
      escape();
      escape();
      out.overlapHeld = policy();
      await tick();
      out.overlapRestored = policy();
      await tick(50);
      out.overlapLater = policy();
      dialog.removeAttribute('closedby');
      escape();
      out.beforeDestroy = policy();
      dialog.closest('dialog').querySelector('#note-form').__creatorCrateNotesEditor.destroy();
      out.afterDestroy = policy();
      // A policy the page sets afterwards is not overwritten by a stale timer.
      dialog.setAttribute('closedby', 'any');
      await tick(50);
      out.later = policy();
      dialog.removeAttribute('closedby');
      return out;
    });
    expect(facts).toEqual({
      overlapHeld: 'none',
      overlapRestored: '',
      overlapLater: '',
      beforeDestroy: 'none',
      afterDestroy: null,
      later: 'any',
    });
    // The released dialog still closes.
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F4: a newer dialog close policy survives timer restoration and editor destruction', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const facts = await t.dialog.evaluate(async (dialog) => {
      const source = dialog.querySelector('#content-editor').shadowRoot.querySelector('.cm-content');
      const escape = () => source.dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Escape', isComposing: true, bubbles: true, composed: true, cancelable: true,
      }));
      const policy = () => dialog.getAttribute('closedby');
      const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

      dialog.setAttribute('closedby', 'closerequest');
      escape();
      const timerHeld = policy();
      dialog.setAttribute('closedby', 'any');
      await tick();
      const timerPreserved = policy();

      escape();
      const nextHeld = policy();
      await tick();
      const nextRestored = policy();

      dialog.setAttribute('closedby', 'closerequest');
      escape();
      const destroyHeld = policy();
      dialog.setAttribute('closedby', 'any');
      dialog.querySelector('#note-form').__creatorCrateNotesEditor.destroy();
      const destroyPreserved = policy();
      await tick();
      return { timerHeld, timerPreserved, nextHeld, nextRestored, destroyHeld, destroyPreserved, later: policy() };
    });
    expect(facts).toEqual({
      timerHeld: 'none',
      timerPreserved: 'any',
      nextHeld: 'none',
      nextRestored: 'any',
      destroyHeld: 'none',
      destroyPreserved: 'any',
      later: 'any',
    });
  });
});

// Samples, on every animation frame, which toolbar tooltips are visible at all
// (any opacity above zero) while `act` moves the one active target.
async function sampleTips(page, t, act, frames = 30) {
  await t.toolbar.evaluate((toolbar, count) => {
    const samples = [];
    window.__tipSamples = samples;
    const tick = () => {
      samples.push([...toolbar.querySelectorAll('.notes-cm-button')]
        .map((button) => [button.getAttribute('aria-label'), parseFloat(getComputedStyle(button, '::after').opacity)])
        .filter(([, opacity]) => opacity > 0));
      if (samples.length < count) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }, frames);
  await act();
  await expect.poll(() => page.evaluate(() => window.__tipSamples.length)).toBe(frames);
  return page.evaluate(() => window.__tipSamples);
}

test('UX-WP01-F2: a tooltip handing off to another hides at once, so no two show in any frame', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    await page.mouse.move(0, 0);

    // Heading, keyboard-focused, fully shown.
    await t.title.focus();
    await page.keyboard.press('Tab');
    await expect(t.tool('Heading')).toBeFocused();
    const handoffs = [
      // Hovering Bold without moving focus.
      [() => t.tool('Bold').hover(), 'Heading', 'Bold'],
      // Leaving the toolbar returns the one tooltip to the focused Heading.
      [() => t.editor.hover(), 'Bold', 'Heading'],
      // A keyboard move from a fully shown tooltip.
      [() => page.keyboard.press('ArrowRight'), 'Heading', 'Bold'],
    ];
    for (const [act, from, to] of handoffs) {
      await expect.poll(async () => (await tooltipFacts(t.tool(from))).opacity).toBe('1');
      const samples = await sampleTips(page, t, act);
      // Never two at once; once the incoming shows, only it does; it still
      // fades in (an intermediate opacity is seen); it ends fully shown.
      expect(samples.filter((visible) => visible.length > 1)).toEqual([]);
      const first = samples.findIndex((visible) => visible.some(([name]) => name === to));
      expect(first).toBeGreaterThan(-1);
      expect(samples.slice(first).every((visible) => visible.length === 1 && visible[0][0] === to)).toBe(true);
      expect(samples.flat().some(([name, opacity]) => name === to && opacity < 1)).toBe(true);
      expect(samples.at(-1)).toEqual([[to, 1]]);
    }
    // Focus ring and accessible description unchanged.
    await expect(t.tool('Bold')).toBeFocused();
    expect(await t.tool('Bold').evaluate((node) => node.matches(':focus-visible'))).toBe(true);
    await expect(t.tool('Bold')).toHaveAccessibleDescription(/\S/);

    expect(await t.markdown()).toBe('Alpha body');
    await t.editor.click();
    await page.keyboard.press('Escape');
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// Notes Editor UX-WP01-F5B (tests reach the source's EditorView as
// EditorView.findFromDOM does, through its content element's tile): the open
// Markdown help strip also explains the
// Markdown source itself: the construct under the pointer, else the one at the
// caret, read from CodeMirror's own parse. Toolbar help still comes first, a
// chosen topic is the fallback, and collapsed help never opens or reads.
const F5B_SOURCE = [
  '# Title heading',
  '',
  'Plain words then **Important text** and *Italic text* and ~~Completed~~ done.',
  '',
  'Escaped \\*\\*not bold\\*\\* stays plain.',
  '',
  '## Second heading',
  '',
  '> Quoted with **bold inside** here',
  '',
  '- Item with `count` code',
  '',
  '1. Numbered item',
  '',
  '- [ ] Open task',
  '- [x] Completed task',
  '',
  'See [Display text](https://example.com) now.',
  '',
  '```js',
  'const total = 1;',
  '```',
  '',
  '| Name | Role |',
  '| ---- | ---- |',
  '| Ada  | Lead |',
  '',
  'Last plain line.',
].join('\n');

// The centre of a source character, scrolled into the editor's and the
// dialog's view first when it is not shown there (scrolling only: no edit,
// selection or history).
const sourcePoint = (t, needle, offset = 0) => t.dialog.locator('#note-form').evaluate(async (form, [text, at]) => {
  const host = form.querySelector('#content-editor');
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const found = view.state.doc.toString().indexOf(text);
  if (found < 0) throw new Error(`no ${text}`);
  const index = found + at;
  const frame = () => new Promise((resolve) => { requestAnimationFrame(resolve); });
  // A dialog scroll in progress (UX-WP01-F6: entering the source) ends first.
  const region = host.closest('.app-dialog-body');
  for (let last = null, still = 0; region && still < 3;) {
    await frame();
    still = region.scrollTop === last ? still + 1 : 0;
    last = region.scrollTop;
  }
  const centre = () => {
    const rect = view.coordsForChar(index);
    return rect && { x: (rect.left + rect.right) / 2, y: (rect.top + rect.bottom) / 2 };
  };
  const shown = (point) => point && document.elementFromPoint(point.x, point.y) === host;
  let point = centre();
  if (!shown(point)) {
    view.dispatch({ effects: view.constructor.scrollIntoView(index, { y: 'center' }) });
    await frame();
    await frame();
    host.scrollIntoView({ block: 'nearest' });
    await frame();
    point = centre();
  }
  if (!shown(point)) throw new Error(`${text}+${at} is not shown`);
  return point;
}, [needle, offset]);
const hoverSource = async (page, t, needle, offset = 0) => {
  const { x, y } = await sourcePoint(t, needle, offset);
  await page.mouse.move(x, y, { steps: 3 });
};
const clickSource = async (page, t, needle, offset = 0) => {
  const { x, y } = await sourcePoint(t, needle, offset);
  await page.mouse.click(x, y);
};
// The topic shown, and its detail from the source.
const shownHelp = (h) => h.strip.evaluate((strip) => {
  const current = strip.querySelector('.notes-cm-help-topic[data-current]');
  return { topic: current.dataset.topic, detail: current.querySelector('.notes-cm-help-context')?.textContent ?? '' };
});
const expectHelp = (h, topic, detail = '', message) => expect.poll(() => shownHelp(h), message).toEqual({ topic, detail });
const sourceHistory = (t) => t.dialog.locator('#note-form').evaluate((form) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  return { text: view.state.doc.toString(), undo: !form.closest('dialog').querySelector('.notes-cm-button[aria-label="Undo"]').disabled };
});
const f5bNote = (t, content = F5B_SOURCE) => t.noteService.createNote({
  chapterId: t.chapter.id, title: 'Formatted Page', content, projectIds: [t.project.id],
});

test('UX-WP01-F5B: pointing at formatted source shows its help in the open strip; ordinary text and leaving fall back', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    await t.open(note);
    await page.mouse.move(0, 0);
    const h = help(t);
    await h.expand();
    const surface = () => t.dialog.locator('#content-editor').evaluate((host) => ({
      overlays: host.shadowRoot.querySelectorAll('.cm-tooltip, [role="tooltip"], [title]').length,
      cursor: getComputedStyle(host.shadowRoot.querySelector('.cm-line')).cursor,
      bodyChildren: document.body.children.length,
      helpTitles: host.parentElement.querySelectorAll('.notes-cm-help [title]').length,
    }));
    const plain = await surface();

    const cases = [
      ['**Important', 0, 'bold'], ['**Important', 1, 'bold'], ['Important text', 4, 'bold'], ['text** and', 5, 'bold'],
      ['*Italic', 0, 'italic'], ['Italic text', 3, 'italic'],
      ['~~Completed', 0, 'strikethrough'], ['Completed~~', 4, 'strikethrough'], ['Completed~~', 10, 'strikethrough'],
      ['# Title', 0, 'heading', 'Level 1'], ['Title heading', 7, 'heading', 'Level 1'], ['## Second', 1, 'heading', 'Level 2'],
      ['> Quoted', 0, 'quote'], ['Quoted with', 2, 'quote'],
      ['- Item', 0, 'bullet'], ['Item with', 2, 'bullet'],
      ['1. Numbered', 0, 'ordered'], ['Numbered item', 3, 'ordered'],
      ['- [ ] Open', 0, 'task'], ['[ ] Open', 1, 'task'], ['Open task', 2, 'task'], ['[x]', 1, 'task'], ['Completed task', 3, 'task'],
      ['[Display', 0, 'link'], ['Display text', 3, 'link'], ['example.com', 2, 'link'], ['com) now', 3, 'link'],
      ['`count', 0, 'code'], ['count` code', 2, 'code'],
      ['```js', 0, 'codeBlock', 'Language: JavaScript'], ['js\nconst', 1, 'codeBlock', 'Language: JavaScript'],
      ['const total', 3, 'codeBlock', 'Language: JavaScript'], ['```\n\n|', 1, 'codeBlock', 'Language: JavaScript'],
      ['| Name', 0, 'table'], ['Role |', 1, 'table'], ['| ----', 3, 'table'], ['Ada', 1, 'table'], ['Lead |', 5, 'table'],
      // Nested: the most specific construct.
      ['bold inside', 2, 'bold'],
    ];
    for (const [needle, offset, topic, detail = ''] of cases) {
      await hoverSource(page, t, needle, offset);
      await expectHelp(h, topic, detail, `${JSON.stringify(needle)}+${offset}`);
    }
    // The picker shows the topic shown; no source text becomes markup.
    expect(await h.value()).toBe('bold');
    await expect(h.strip.locator('.notes-cm-help-context')).toHaveText(['', '']);

    // Ordinary text and escaped marks fall back (an unused caret: Markdown basics).
    for (const [needle, offset] of [['Plain words', 2], ['\\*\\*not', 1], ['not bold', 2], ['stays plain', 1], ['Last plain', 3], ['See [', 1]]) {
      await hoverSource(page, t, 'Important text', 2);
      await expectHelp(h, 'bold');
      await hoverSource(page, t, needle, offset);
      await expectHelp(h, 'general', '', `${needle}+${offset}`);
    }
    // Leaving the source falls back too.
    await hoverSource(page, t, 'Second heading', 3);
    await expectHelp(h, 'heading', 'Level 2');
    await page.mouse.move(0, 0);
    await expectHelp(h, 'general');

    // Moving within one construct changes nothing in the strip.
    await hoverSource(page, t, 'Important text', 1);
    await expectHelp(h, 'bold');
    await h.strip.evaluate((strip) => {
      window.__helpMutations = 0;
      window.__helpObserver = new MutationObserver((records) => { window.__helpMutations += records.length; });
      window.__helpObserver.observe(strip, { subtree: true, attributes: true, childList: true, characterData: true });
    });
    for (let offset = 2; offset < 12; offset += 1) await hoverSource(page, t, 'Important text', offset);
    await page.evaluate(() => new Promise((resolve) => { requestAnimationFrame(() => requestAnimationFrame(resolve)); }));
    expect(await page.evaluate(() => { window.__helpObserver.disconnect(); return window.__helpMutations; })).toBe(0);
    // No tooltip or overlay, no title, no cursor change over formatted source.
    expect(await surface()).toEqual(plain);

    expect(await t.markdown()).toBe(F5B_SOURCE);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F5B: the caret’s Markdown shows its help: clicks, arrow keys, edits and the primary selection', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f5bNote(t, '# Heading one\nplain text **bold** end\n\n```python\ncode\n```\nlast');
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    await page.mouse.move(0, 0);
    await expectHelp(h, 'general');

    // A click inside formatting: once the pointer leaves, the caret's context stays.
    await clickSource(page, t, 'Heading one', 3);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'heading', 'Level 1');
    // Arrow keys into and out of formatting.
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Home');
    await expectHelp(h, 'general');
    for (let i = 0; i < 11; i += 1) await page.keyboard.press('ArrowRight');
    await expectHelp(h, 'general');
    await page.keyboard.press('ArrowRight');
    await expectHelp(h, 'bold');
    await page.keyboard.press('End');
    await expectHelp(h, 'general');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await expectHelp(h, 'codeBlock', 'Language: Python');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('End');
    await page.keyboard.press('ArrowUp');
    await expectHelp(h, 'general');

    // Typing that makes, then unmakes, formatting.
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('End');
    await page.keyboard.type(' ~~x~~');
    await expectHelp(h, 'strikethrough');
    await page.keyboard.press('Backspace');
    await expectHelp(h, 'general');
    await page.keyboard.type('~');
    await expectHelp(h, 'strikethrough');
    await page.keyboard.press('Home');
    await page.keyboard.type('## ');
    await expectHelp(h, 'heading', 'Level 2');

    // Several selections: the primary one decides, and nothing selects for help.
    await clickSource(page, t, 'Heading one', 2);
    await clickSource(page, t, 'bold**', 2);
    await page.keyboard.down('Control');
    await clickSource(page, t, 'Heading one', 4);
    await page.keyboard.up('Control');
    await page.mouse.move(0, 0);
    const selection = () => t.dialog.locator('#note-form').evaluate((form) => {
      const { selection: s } = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view.state;
      return { ranges: s.ranges.length, main: s.mainIndex };
    });
    expect((await selection()).ranges).toBe(2);
    await expectHelp(h, 'heading', 'Level 1');
    await t.dialog.locator('#note-form').evaluate((form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const { selection: s } = view.state;
      // The range in `plain text **bold** end`, below the heading's line.
      const bold = s.ranges.findIndex((range) => range.head > view.state.doc.line(1).to);
      view.dispatch({ selection: s.constructor.create(s.ranges, bold) });
    });
    await expectHelp(h, 'bold');
    const before = await selection();
    await page.mouse.move(5, 5);
    expect(await selection()).toEqual(before);
  });
});

test('UX-WP01-F5B: toolbar help comes first, then the pointer’s source, then the caret, then a chosen topic', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    // The caret in Bold.
    await clickSource(page, t, 'Important text', 3);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');

    // 1. A toolbar control pointed to, over the caret's Bold; leaving returns to it.
    await t.tool('Italic').hover();
    await expectHelp(h, 'italic');
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');
    // 2. Source under the pointer over the caret; the toolbar over both.
    await hoverSource(page, t, 'Second heading', 2);
    await expectHelp(h, 'heading', 'Level 2');
    await t.tool('Link').hover();
    await expectHelp(h, 'link');
    await hoverSource(page, t, 'Second heading', 3);
    await expectHelp(h, 'heading', 'Level 2');
    // Keyboard focus in the toolbar over the pointer's source.
    await t.tool('Bold').focus();
    await expectHelp(h, 'bold');
    await page.keyboard.press('ArrowRight');
    await expectHelp(h, 'italic');
    await t.editor.focus();
    await expectHelp(h, 'heading', 'Level 2');
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');

    // 4. A chosen topic sets the caret aside. Entering the source afresh, in
    // one movement, takes over at once; leaving shows the chosen topic, not
    // the caret's stale Bold. (UX-WP01-F5B-F1 covers a pointer resting there.)
    await h.choose('table');
    await expectHelp(h, 'table');
    const point = await sourcePoint(t, 'Second heading', 1);
    await page.mouse.move(point.x, point.y);
    await expectHelp(h, 'heading', 'Level 2');
    await page.mouse.move(0, 0);
    await expectHelp(h, 'table');
    // So does the caret moving: into ordinary text (the chosen topic stays),
    // then into the link.
    await clickSource(page, t, 'Plain words', 2);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'table');
    await clickSource(page, t, 'Display text', 2);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'link');
    // The picker by keyboard still chooses, over the caret's Link.
    await h.trigger.focus();
    await page.keyboard.press('Enter');
    await expect(h.dropdown).toHaveAttribute('open', '');
    await page.keyboard.press('Tab');
    await expect(h.panel.locator('input[value="link"]')).toBeFocused();
    await page.keyboard.press('ArrowDown');
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expectHelp(h, 'code');
    await expect(h.trigger).toBeFocused();
    expect(await t.markdown()).toBe(F5B_SOURCE);
  });
});

// UX-WP01-F5B-F1: the pointer, the caret and a chosen topic take turns as
// deliberate use moves between them.
// The editor scrolls and remeasures, with no pointer movement.
const passiveViewUpdate = (t) => t.dialog.locator('#note-form').evaluate(async (form) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  view.scrollDOM.dispatchEvent(new Event('scroll'));
  view.requestMeasure();
  await new Promise((resolve) => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
});
// A pointer movement queues its frame, then, before that frame, a keyboard
// caret move (CodeMirror's `select` event, as cursor keys send it) to `target`.
const pointerThenKeyCaret = (t, point, target) => t.dialog.locator('#note-form').evaluate(async (form, [p, needle]) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  view.scrollDOM.dispatchEvent(new PointerEvent('pointermove', {
    clientX: p.x, clientY: p.y, pointerType: 'mouse', bubbles: true, composed: true,
  }));
  const anchor = view.state.doc.toString().indexOf(needle) + needle.length;
  view.dispatch({ selection: { anchor }, userEvent: 'select' });
  await new Promise((resolve) => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
}, [point, target]);

test('UX-WP01-F5B-F1: keys and typing take help back from a resting pointer; moving it again returns it', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    // The caret in Bold; the pointer then rests on a separate heading.
    await clickSource(page, t, 'Important text', 3);
    await hoverSource(page, t, 'Second heading', 3);
    await expectHelp(h, 'heading', 'Level 2');
    const rest = await sourcePoint(t, 'Second heading', 3);

    // Keyboard navigation: the caret's (ordinary) text, not the heading.
    await page.keyboard.press('End');
    await expectHelp(h, 'general');
    // Typing new Markdown: its help, with the pointer never moved.
    await page.keyboard.type(' ~~new~~');
    await expectHelp(h, 'strikethrough');
    // A resting pointer (re-sent where it is, or nudged within 4px), the
    // editor's scrolling and its view updates never give it back.
    await page.mouse.move(rest.x, rest.y);
    await page.mouse.move(rest.x + 2, rest.y + 1);
    await passiveViewUpdate(t);
    await page.waitForTimeout(100);
    expect(await shownHelp(h)).toEqual({ topic: 'strikethrough', detail: '' });

    // A deliberate move over the source: hover help resumes.
    await hoverSource(page, t, 'Second heading', 8);
    await expectHelp(h, 'heading', 'Level 2');
    await hoverSource(page, t, 'Italic text', 2);
    await expectHelp(h, 'italic');

    // A pointer frame already queued cannot reinstall the pointer after a
    // keyboard caret move in the same frame.
    const heading = await sourcePoint(t, 'Second heading', 2);
    await pointerThenKeyCaret(t, heading, '~~new~~');
    expect(await shownHelp(h)).toEqual({ topic: 'strikethrough', detail: '' });
    await page.waitForTimeout(100);
    expect(await shownHelp(h)).toEqual({ topic: 'strikethrough', detail: '' });

    // A click in the source is the pointer's own: hover help stays with it.
    await clickSource(page, t, 'Second heading', 4);
    await expectHelp(h, 'heading', 'Level 2');
    expect(await t.markdown()).toBe(F5B_SOURCE.replace('done.', 'done. ~~new~~'));
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F5B-F1: after choosing a topic, entering the source takes over at once; a pointer left resting there does not', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    await clickSource(page, t, 'Important text', 3);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');

    // Table chosen, then one pointer movement straight onto a heading.
    await h.choose('table');
    await expectHelp(h, 'table');
    const heading = await sourcePoint(t, 'Second heading', 2);
    await page.mouse.move(heading.x, heading.y);
    await expectHelp(h, 'heading', 'Level 2');
    await page.mouse.move(0, 0);
    await expectHelp(h, 'table');

    // Chosen with the pointer over the source, under the open panel: once the
    // panel closes, the resting (or barely moved) pointer leaves it shown.
    await h.trigger.click();
    await expect(h.dropdown).toHaveAttribute('open', '');
    // The first option shown in the open panel that lies over the source.
    const hostBox = await t.dialog.locator('#content-editor').boundingBox();
    let resting = null;
    let at = null;
    for (const topic of ['quote', 'bullet', 'ordered', 'task', 'link', 'code', 'codeBlock', 'tableEdit']) {
      const box = await h.option(topic).boundingBox();
      const point = box && { x: Math.round(box.x + box.width / 2), y: Math.round(box.y + box.height / 2) };
      if (!point || point.y < hostBox.y + 8 || point.y > hostBox.y + hostBox.height - 8) continue;
      if (!(await h.option(topic).evaluate((label, q) => label.contains(document.elementFromPoint(q.x, q.y)), point))) continue;
      resting = topic;
      at = point;
      break;
    }
    expect(resting, 'an open option lies over the source').not.toBeNull();
    await page.mouse.move(at.x, at.y, { steps: 3 });
    await page.mouse.click(at.x, at.y);
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    await expectHelp(h, resting);
    const overSource = await t.dialog.locator('#content-editor')
      .evaluate((host, p) => document.elementFromPoint(p.x, p.y) === host, at);
    expect(overSource, 'the chosen option lay over the source').toBe(true);
    await page.mouse.move(at.x, at.y);
    await page.mouse.move(at.x + 2, at.y + 1);
    await page.waitForTimeout(100);
    expect(await shownHelp(h)).toEqual({ topic: resting, detail: '' });
    // A deliberate movement there reads the source again.
    await page.mouse.move(heading.x, heading.y, { steps: 2 });
    await expectHelp(h, 'heading', 'Level 2');

    // Chosen by keyboard with the pointer resting on the heading: the
    // chosen topic stays until the pointer moves 4px or more.
    await h.trigger.focus();
    await page.keyboard.press('Enter');
    await expect(h.dropdown).toHaveAttribute('open', '');
    await page.keyboard.press('Tab');
    await page.keyboard.press('ArrowDown');
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    const chosen = await h.value();
    expect(chosen).not.toBe('heading');
    await expectHelp(h, chosen);
    await page.mouse.move(heading.x + 1, heading.y);
    await page.waitForTimeout(100);
    expect(await shownHelp(h)).toEqual({ topic: chosen, detail: '' });
    await page.mouse.move(heading.x + 30, heading.y, { steps: 3 });
    await expectHelp(h, 'heading', 'Level 2');
    expect(await t.markdown()).toBe(F5B_SOURCE);
  });
});

test('UX-WP01-F5B-F1: a code block’s language reads as the highlighter matched it', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = '```python3\ndef total():\n    return 1\n```\n\n```zz-unknown\nreturn 1\n```\n\n```\nreturn 1\n```\n\n```title="python"\nreturn 2\n```\n';
    const note = f5bNote(t, source);
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    // python3 is highlighted as Python, and its help says so.
    const keyword = t.dialog.locator('#content-editor .cm-line', { hasText: 'return 1' }).first().locator('span', { hasText: /^return$/ });
    await expect(keyword).toHaveCount(1);
    const plainColor = await t.editor.evaluate((node) => getComputedStyle(node).color);
    expect(await keyword.evaluate((node) => getComputedStyle(node).color)).not.toBe(plainColor);
    await hoverSource(page, t, 'return 1', 2);
    await expectHelp(h, 'codeBlock', 'Language: Python');
    await clickSource(page, t, 'def total', 2);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'codeBlock', 'Language: Python');
    // An unknown language, and no language, as before.
    await hoverSource(page, t, 'zz-unknown', 2);
    await expectHelp(h, 'codeBlock', 'Language: zz-unknown (not highlighted)');
    await hoverSource(page, t, '```\nreturn', 5);
    await expectHelp(h, 'codeBlock', 'No language');
    // Metadata alone names no language, even when its value is one.
    await hoverSource(page, t, 'return 2', 2);
    await expectHelp(h, 'codeBlock', 'No language');
    expect(await t.markdown()).toBe(source);
  });
});

test('UX-WP01-F5B: collapsed help stays collapsed and unread; opened, it shows the current context and settles', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    await t.open(note);
    await page.mouse.move(0, 0);
    const h = help(t);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    // Pointing at and moving the caret through formatted source never opens help
    // nor changes its (hidden) topic.
    await hoverSource(page, t, 'Important text', 2);
    await clickSource(page, t, 'Second heading', 2);
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowUp');
    await hoverSource(page, t, 'const total', 2);
    await page.waitForTimeout(100);
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(h.body).toBeHidden();
    expect(await shownHelp(h)).toEqual({ topic: 'general', detail: '' });
    // Toolbar tooltips still work.
    await t.tool('Bold').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('1');
    expect(await keptPreference(page)).toBeNull();

    // Opened, it shows the caret's context at once (the pointer is on the toggle).
    await h.toggle.click();
    await expectHelp(h, 'heading', 'Level 2');
    expect(await keptPreference(page)).toBeNull();

    // UX-WP01-F6: the strip fits each topic, so source context may resize it;
    // the editor's frame still ends where it did, and a resting pointer whose
    // text moved with the resize never changes the topic again (no feedback).
    // Measured from the strip's top, since pointing may scroll the dialog.
    const layout = () => h.strip.evaluate((strip) => {
      const box = strip.getBoundingClientRect();
      const editor = strip.closest('form').querySelector('#content-editor').getBoundingClientRect();
      return { strip: box.height, editorEnd: Math.round(editor.bottom - box.top) };
    });
    const base = await layout();
    for (const [needle, offset, topic] of [['Important', 2, 'bold'], ['```js', 1, 'codeBlock'], ['Ada', 1, 'table'],
      ['Open task', 1, 'task'], ['# Title', 2, 'heading'], ['Plain words', 1, 'heading']]) {
      await hoverSource(page, t, needle, offset);
      await expect.poll(async () => (await shownHelp(h)).topic).toBe(topic);
      const settled = await layout();
      expect(settled.editorEnd, needle).toBe(base.editorEnd);
      await page.waitForTimeout(150);
      expect((await shownHelp(h)).topic, needle).toBe(topic);
      expect(await layout(), needle).toEqual(settled);
    }
    // A long language name stays on its one line.
    await t.dialog.locator('#note-form').evaluate((form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const at = view.state.doc.toString().indexOf('```js') + 3;
      view.dispatch({ changes: { from: at, to: at + 2, insert: 'averyveryverylonglanguagename-with-more-words' } });
    });
    await hoverSource(page, t, 'const total', 2);
    await expectHelp(h, 'codeBlock', 'Language: averyveryverylonglangua… (not highlighted)');
    expect((await layout()).editorEnd).toBe(base.editorEnd);

    // Keep open still governs new editors; collapsing again stops reading.
    await h.keep.check();
    expect(await keptPreference(page)).toBe('1');
    await h.keep.uncheck();
    expect(await keptPreference(page)).toBeNull();
    await h.toggle.click();
    await hoverSource(page, t, 'Ada', 1);
    await page.waitForTimeout(100);
    await expect(h.body).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F5B: a long note scrolled by the wheel, with wrapped lines, reads the text under the pointer without slowing typing', async ({ page }) => {
  await withProject(page, async (t) => {
    const filler = Array.from({ length: 1500 }, (_, index) => `Filler line ${index} with **bold ${index}** and \`code ${index}\`.`);
    const wrapped = `${'plain '.repeat(60)}then **wrapped bold** at the end.`;
    const content = [...filler.slice(0, 900), wrapped, ...filler.slice(900)].join('\n\n');
    const note = f5bNote(t, content);
    await t.visit();
    await t.open(note);
    const h = help(t);
    await h.expand();
    // The wheel scrolls the editor itself; the text now under a resting pointer counts.
    const scroller = () => t.dialog.locator('#content-editor').evaluate((host) => host.shadowRoot.querySelector('.cm-scroller').scrollTop);
    // UX-WP01-F6: the taller editor is brought fully into the dialog's view first.
    await t.dialog.locator('#content-editor').evaluate((host) => host.scrollIntoView({ block: 'nearest' }));
    const box = await t.dialog.locator('#content-editor').boundingBox();
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    for (let i = 0; i < 20; i += 1) await page.mouse.wheel(0, 2000);
    await expect.poll(scroller).toBeGreaterThan(30000);
    const top = await scroller();
    // A line the wheel brought into view, pointed at by coordinates only (no
    // scrolling effect): the editor stays where the wheel left it.
    const at = await t.dialog.locator('#note-form').evaluate((form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const text = view.state.doc.toString();
      const middle = view.lineBlockAtHeight(view.scrollDOM.scrollTop + view.scrollDOM.clientHeight / 2).from;
      const from = text.indexOf('Filler line ', middle);
      const n = /^Filler line (\d+)/.exec(text.slice(from))[1];
      const rect = (needle, offset) => {
        const r = view.coordsForChar(text.indexOf(needle, from) + offset);
        return r && { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
      };
      return { n, bold: rect(`bold ${n}**`, 2), plain: rect(`Filler line ${n} `, 2), code: rect(`code ${n}\``, 1) };
    });
    expect(Number(at.n)).toBeGreaterThan(300);
    for (const [point, topic] of [[at.bold, 'bold'], [at.plain, 'general'], [at.code, 'code']]) {
      await page.mouse.move(point.x, point.y, { steps: 2 });
      await expectHelp(h, topic);
    }
    expect(await scroller()).toBe(top);

    // A wrapped line: its bold on a later visual row, plain text on the first.
    const wrap = await t.dialog.locator('#note-form').evaluate(async (form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const text = view.state.doc.toString();
      const bold = text.indexOf('wrapped bold') + 3;
      view.dispatch({ effects: view.constructor.scrollIntoView(bold, { y: 'center' }) });
      await new Promise((resolve) => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
      const centre = (r) => ({ x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
      const first = view.coordsForChar(text.indexOf('plain plain') + 1);
      const end = view.coordsForChar(bold);
      return { first: centre(first), bold: centre(end), rows: Math.round((end.top - first.top) / view.defaultLineHeight) };
    });
    expect(wrap.rows).toBeGreaterThanOrEqual(1);
    await page.mouse.move(wrap.bold.x, wrap.bold.y, { steps: 2 });
    await expectHelp(h, 'bold');
    await page.mouse.move(wrap.first.x, wrap.first.y, { steps: 2 });
    await expectHelp(h, 'general');
    // Scrolled under the resting pointer by the wheel: the help follows.
    await page.mouse.move(wrap.bold.x, wrap.bold.y, { steps: 2 });
    await expectHelp(h, 'bold');
    await page.mouse.wheel(0, 1200);
    await expect.poll(async () => (await shownHelp(h)).topic).not.toBe('bold');

    // Pointer moves cost little: 500 synthetic moves dispatch quickly, read once a frame.
    const cost = await t.dialog.locator('#note-form').evaluate(async (form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const rect = view.scrollDOM.getBoundingClientRect();
      let frames = 0;
      const original = window.requestAnimationFrame;
      window.requestAnimationFrame = (callback) => { frames += 1; return original.call(window, callback); };
      const started = performance.now();
      for (let i = 0; i < 500; i += 1) {
        view.scrollDOM.dispatchEvent(new PointerEvent('pointermove', {
          bubbles: true, pointerType: 'mouse', clientX: rect.left + 40 + (i % 200), clientY: rect.top + 40 + (i % 50),
        }));
      }
      const elapsed = performance.now() - started;
      await new Promise((resolve) => { original.call(window, () => original.call(window, resolve)); });
      window.requestAnimationFrame = original;
      return { elapsed, frames };
    });
    expect(cost.frames).toBeLessThanOrEqual(2);
    expect(cost.elapsed).toBeLessThan(200);

    // Typing in the long note with help open: each keystroke's update stays cheap.
    const typing = () => t.dialog.locator('#note-form').evaluate(async (form) => {
      const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      const at = view.state.doc.toString().indexOf('wrapped bold') + 4;
      const started = performance.now();
      for (let i = 0; i < 200; i += 1) view.dispatch({ changes: { from: at + i, insert: 'x' }, selection: { anchor: at + i + 1 }, userEvent: 'input.type' });
      const elapsed = performance.now() - started;
      view.dispatch({ changes: { from: at, to: at + 200 } });
      return elapsed;
    });
    const opened = Math.min(await typing(), await typing());
    await h.toggle.click();
    const collapsed = Math.min(await typing(), await typing());
    expect(opened).toBeLessThan(collapsed * 2 + 100);
  });
});

test('UX-WP01-F5B: help from the source never edits, dirties or records history, and remounts leave one set of listeners', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await page.addInitScript(() => {
    // Live pointermove listeners on CodeMirror scrollers, across editor mounts.
    window.__scrollerListeners = 0;
    const add = EventTarget.prototype.addEventListener;
    const remove = EventTarget.prototype.removeEventListener;
    const tracked = new WeakMap();
    EventTarget.prototype.addEventListener = function patchedAdd(type, handler, options) {
      if (type === 'pointermove' && this.classList?.contains('cm-scroller') && handler) {
        const set = tracked.get(this) || new Set();
        if (!set.has(handler)) window.__scrollerListeners += 1;
        set.add(handler);
        tracked.set(this, set);
      }
      return add.call(this, type, handler, options);
    };
    EventTarget.prototype.removeEventListener = function patchedRemove(type, handler, options) {
      if (type === 'pointermove' && tracked.get(this)?.delete(handler)) window.__scrollerListeners -= 1;
      return remove.call(this, type, handler, options);
    };
  });
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    await t.visit();
    const h = help(t);
    for (let round = 0; round < 3; round += 1) {
      await t.open(note);
      await h.expand();
      await hoverSource(page, t, 'Important text', 2);
      await expectHelp(h, 'bold');
      await clickSource(page, t, 'Second heading', 2);
      await page.keyboard.press('ArrowDown');
      await page.keyboard.press('ArrowUp');
      await hoverSource(page, t, 'const total', 2);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript');
      await h.choose('quote');
      await t.tool('Bold').hover();
      await page.mouse.move(0, 0);
      // Untouched: the same source, no Undo step, and closing asks nothing.
      expect(await sourceHistory(t)).toEqual({ text: F5B_SOURCE, undo: false });
      await expect(page.locator('.notes-cm-help')).toHaveCount(1);
      await expect.poll(() => page.evaluate(() => window.__scrollerListeners)).toBe(1);
      await t.close.click();
      await expect(t.confirmation).toBeHidden();
      await expect(t.dialog).toBeHidden();
    }
    // A mounted editor with help collapsed, then destroyed by the next mount.
    await t.open(t.alpha);
    await expect.poll(() => page.evaluate(() => window.__scrollerListeners)).toBe(1);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(note).content).toBe(F5B_SOURCE);
    // Under the production CSP: no violations, and no new requests from help.
    expect(await violations()).toEqual([]);
  });
});

// UX-WP01-F6: manual-acceptance corrections. "Keep open" shows only while the
// help is expanded, over the end of a full-width disclosure row; the help is
// more compact and fits the topic shown; entering the source brings the editor
// to the top of the dialog's scrolling body; the default editor is taller.
const scrollFacts = (t) => t.dialog.locator('#content-editor').evaluate((host) => {
  const region = host.closest('.app-dialog-body');
  const wrapper = host.closest('.notes-editor--codemirror');
  return {
    scrollTop: region.scrollTop,
    scrollable: region.scrollHeight > region.clientHeight + 1,
    offset: wrapper.getBoundingClientRect().top - region.getBoundingClientRect().top - region.clientTop,
  };
});
// Waits until the dialog body has not scrolled for a few frames.
const scrollSettled = (t) => t.dialog.locator('#content-editor').evaluate(async (host) => {
  const region = host.closest('.app-dialog-body');
  const frame = () => new Promise((resolve) => { requestAnimationFrame(resolve); });
  for (let last = null, still = 0; still < 4;) {
    await frame();
    still = region.scrollTop === last ? still + 1 : 0;
    last = region.scrollTop;
  }
  return region.scrollTop;
});
const resetDialogScroll = (t) => t.dialog.locator('#content-editor').evaluate((host) => {
  host.closest('.app-dialog-body').scrollTop = 0;
});
const sourceSelection = (t) => t.dialog.locator('#note-form').evaluate((form) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const { from, to } = view.state.selection.main;
  return view.state.sliceDoc(from, to);
});

test('UX-WP01-F6: Keep open shows only while help is expanded, over the end of a full-width disclosure row', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    const row = () => h.strip.evaluate((strip) => {
      const box = (node) => node.getBoundingClientRect();
      const header = strip.querySelector('.notes-cm-help-header');
      const toggle = strip.querySelector('.notes-cm-help-toggle');
      const keep = strip.querySelector('.notes-cm-help-keep');
      const text = toggle.querySelector('span');
      return {
        header: box(header), toggle: box(toggle), keep: box(keep), text: box(text),
        background: getComputedStyle(toggle).backgroundColor,
        keepShown: getComputedStyle(keep).display !== 'none',
        // What a pointer meets at the row's far start and far end.
        atEnd: document.elementFromPoint(box(header).right - 3, box(header).top + box(header).height / 2)?.closest('.notes-cm-help-toggle, .notes-cm-help-keep')?.className ?? null,
        atStart: document.elementFromPoint(box(header).left + 3, box(header).top + box(header).height / 2)?.closest('.notes-cm-help-toggle')?.className ?? null,
      };
    });
    for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 700 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(t.alpha);
      await page.mouse.move(0, 0);

      // Collapsed: no Keep open; the disclosure is the whole row, end to end.
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      await expect(h.keepInput).toBeHidden();
      let r = await row();
      expect(r.keepShown, label).toBe(false);
      expect(r.toggle.left, label).toBeLessThanOrEqual(r.header.left + 0.5);
      expect(r.toggle.right, label).toBeGreaterThanOrEqual(r.header.right - 0.5);
      expect(r.atStart, label).toContain('notes-cm-help-toggle');
      expect(r.atEnd, label).toContain('notes-cm-help-toggle');
      // Its highlight spans the row: pointed at near its far end.
      const idle = r.background;
      await page.mouse.move(r.header.right - 4, r.header.top + r.header.height / 2);
      await expect.poll(async () => (await row()).background, label).not.toBe(idle);
      // Clicking near the far end expands it.
      await page.mouse.click(r.header.right - 4, r.header.top + r.header.height / 2);
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');

      // Expanded: Keep open, exactly so named, over the row's end; the row
      // still spans the full width beneath it, and its text is never covered.
      await expect(h.keep).toBeVisible();
      await expect(h.keep).toHaveAccessibleName('Keep open');
      await expect(h.strip.locator('.notes-cm-help-keep')).toHaveText('Keep open');
      r = await row();
      expect(r.keepShown, label).toBe(true);
      expect(r.toggle.left, label).toBeLessThanOrEqual(r.header.left + 0.5);
      expect(r.toggle.right, label).toBeGreaterThanOrEqual(r.header.right - 0.5);
      expect(r.keep.right, label).toBeLessThanOrEqual(r.header.right + 0.5);
      expect(r.keep.top, label).toBeGreaterThanOrEqual(r.toggle.top - 0.5);
      expect(r.keep.bottom, label).toBeLessThanOrEqual(r.toggle.bottom + 0.5);
      expect(r.text.right, label).toBeLessThan(r.keep.left);
      expect(r.atEnd, label).toContain('notes-cm-help-keep');
      // The highlight still runs the whole row while Keep open is pointed at.
      await page.mouse.move(r.keep.left + r.keep.width / 2, r.keep.top + r.keep.height / 2);
      await expect.poll(async () => (await row()).background, label).not.toBe(idle);

      // Keep open is its own target: clicking it checks it, not the disclosure.
      await h.keep.click();
      await expect(h.keep).toBeChecked();
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
      await h.keep.click();
      await expect(h.keep).not.toBeChecked();
      expect(await keptPreference(page)).toBeNull();

      // Keyboard: the toggle, then Keep open; Enter collapses, hiding it.
      await h.toggle.focus();
      await page.keyboard.press('Tab');
      await expect(h.keep).toBeFocused();
      await page.keyboard.press('Shift+Tab');
      await expect(h.toggle).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
      await expect(h.keepInput).toBeHidden();
      await page.keyboard.press('Space');
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
      await expect(h.keep).toBeVisible();

      expect(await t.markdown(), label).toBe('Alpha body');
      await t.close.click();
      await expect(t.confirmation).toBeHidden();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F6: the help is compact and as tall as the topic shown, short or long, without clipping', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const h = help(t);
    const facts = () => h.strip.evaluate((strip) => {
      const box = (node) => node.getBoundingClientRect();
      const body = strip.querySelector('.notes-cm-help-body');
      const current = strip.querySelector('.notes-cm-help-topic[data-current]');
      const style = getComputedStyle(body);
      const parts = [...current.children].map(box);
      return {
        strip: box(strip).height,
        header: box(strip.querySelector('.notes-cm-help-header')).height,
        padTop: parseFloat(style.paddingTop),
        padBottom: parseFloat(style.paddingBottom),
        // Blank space below the topic's last part (and the picker), in the body.
        blank: box(body).bottom - parseFloat(style.paddingBottom)
          - Math.max(box(strip.querySelector('.notes-cm-help-dropdown summary')).bottom, ...parts.map((part) => part.bottom)),
        gaps: parts.slice(1).map((part, index) => part.top - parts[index].bottom),
        fontSize: parseFloat(getComputedStyle(current.querySelector('.notes-cm-help-description')).fontSize),
        clipped: [...current.querySelectorAll('p, .notes-cm-help-code, .notes-cm-help-example')]
          .filter((node) => node.scrollWidth > node.clientWidth + 1 || node.scrollHeight > node.clientHeight + 1).length,
        overflowX: body.scrollWidth > body.clientWidth + 1 || strip.scrollWidth > strip.clientWidth + 1,
        pageFits: document.documentElement.scrollWidth <= innerWidth,
        // Only the current topic takes room.
        laidOut: [...strip.querySelectorAll('.notes-cm-help-topic')].filter((panel) => panel.getClientRects().length > 0).length,
      };
    });
    for (const viewport of [{ width: 1280, height: 900 }, { width: 390, height: 844 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(t.alpha);
      await page.mouse.move(0, 0);
      // The collapsed header is one compact row (was 2rem).
      expect((await facts()).header, label).toBeLessThanOrEqual(28.5);
      await h.expand();
      const heights = {};
      for (const topic of ['bold', 'general', 'link', 'table', 'codeBlock']) {
        await h.choose(topic);
        const f = await facts();
        const at = `${label} ${topic}`;
        expect(f.laidOut, at).toBe(1);
        expect(f.pageFits, at).toBe(true);
        expect(f.overflowX, at).toBe(false);
        expect(f.clipped, at).toBe(0);
        // Compact: little padding and tight rows, at a readable size.
        expect(f.padTop, at).toBe(0);
        expect(f.padBottom, at).toBeLessThanOrEqual(3);
        expect(f.header, at).toBeLessThanOrEqual(28.5);
        f.gaps.forEach((gap) => expect(gap, at).toBeLessThanOrEqual(2));
        expect(f.fontSize, at).toBeGreaterThanOrEqual(13);
        // As tall as this topic and no taller.
        expect(f.blank, at).toBeLessThanOrEqual(1);
        expect(f.blank, at).toBeGreaterThanOrEqual(-0.5);
        heights[topic] = f.strip;
      }
      // A short topic gives the editor more room than a long one.
      expect(heights.bold, label).toBeLessThan(heights.codeBlock - 10);
      // And switching back shrinks it again.
      await h.choose('bold');
      expect((await facts()).strip, label).toBeCloseTo(heights.bold, 0);
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F6: entering the source brings the editor to the top of the dialog, keeping focus, selection and help', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = f5bNote(t);
    const h = help(t);
    for (const viewport of [{ width: 1280, height: 720 }, { width: 390, height: 700 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(note);
      await page.mouse.move(0, 0);
      await h.expand();
      await resetDialogScroll(t);
      const start = await scrollFacts(t);
      expect(start.scrollable, label).toBe(true);
      expect(start.offset, label).toBeGreaterThan(20);

      // A click into the source: the caret lands where clicked, the editor
      // keeps focus, and the dialog then brings the editor up to its top.
      await clickSource(page, t, 'Second heading', 2);
      await expect(t.editor).toBeFocused();
      await scrollSettled(t);
      const after = await scrollFacts(t);
      expect(after.scrollTop, label).toBeGreaterThan(0);
      expect(after.offset, label).toBeGreaterThanOrEqual(0);
      // Near the top, with room above the toolbar for one tooltip line.
      expect(after.offset, label).toBeLessThanOrEqual(40);
      await expect(t.editor).toBeFocused();
      // The caret's help is the clicked Markdown's.
      await expectHelp(h, 'heading', 'Level 2');

      // Clicks, typing and arrows in the focused source never scroll it again.
      await page.evaluate(() => { document.querySelector('#note-edit-dialog .app-dialog-body').scrollTop -= 15; });
      // (Finding the text may reveal it; the editor keeps focus throughout.)
      const target = await sourcePoint(t, 'Important text', 2);
      const nudged = await scrollFacts(t);
      await page.mouse.click(target.x, target.y);
      await page.keyboard.press('ArrowRight');
      await page.keyboard.press('End');
      expect((await scrollFacts(t)).scrollTop, label).toBe(nudged.scrollTop);
      await page.waitForTimeout(250);
      expect((await scrollFacts(t)).scrollTop, label).toBe(nudged.scrollTop);

      // A drag selection made on entry selects what was dragged over; the
      // dialog moves only after the release.
      await t.title.focus();
      await resetDialogScroll(t);
      await scrollSettled(t);
      // Pointing first, as a writer does, then pressing where the text is.
      await hoverSource(page, t, 'Plain words', 0);
      await page.waitForTimeout(100);
      const from = await sourcePoint(t, 'Plain words', 0);
      const to = await sourcePoint(t, 'Plain words', 11);
      await page.mouse.move(from.x - 2, from.y);
      await page.waitForTimeout(100);
      // Arriving at the text never moves it from under the pointer.
      expect(await sourcePoint(t, 'Plain words', 0), label).toEqual(from);
      const pressedAt = (await scrollFacts(t)).scrollTop;
      await page.mouse.down();
      await page.mouse.move(to.x, to.y, { steps: 6 });
      await page.waitForTimeout(150);
      expect((await scrollFacts(t)).scrollTop, label).toBe(pressedAt);
      await page.mouse.up();
      await expect(t.editor).toBeFocused();
      expect(await sourceSelection(t), label).toBe('Plain words');
      await scrollSettled(t);
      expect((await scrollFacts(t)).offset, label).toBeLessThanOrEqual(40);
      expect(await sourceSelection(t), label).toBe('Plain words');

      // Keyboard entry (Tab from the help's topic picker) brings it up too.
      await resetDialogScroll(t);
      await h.trigger.focus();
      await page.keyboard.press('Tab');
      await expect(t.editor).toBeFocused();
      await scrollSettled(t);
      expect((await scrollFacts(t)).offset, label).toBeLessThanOrEqual(40);
      expect((await scrollFacts(t)).offset, label).toBeGreaterThanOrEqual(0);

      // The editor still reads the text under a moved pointer, after the scroll.
      await hoverSource(page, t, 'const total', 2);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript');

      // Untouched source; closing asks nothing.
      expect((await sourceHistory(t)).undo, label).toBe(false);
      await t.close.click();
      await expect(t.confirmation).toBeHidden();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(t.saved(note).content).toBe(F5B_SOURCE);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F6: the default editor is taller, scrolls inside, and keeps Save and Connections reachable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const long = Array.from({ length: 150 }, (_, index) => `Line ${index + 1} with **bold** text`).join('\n');
    const longNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Long Page', content: long, projectIds: [t.project.id] });
    const rem = 16;
    const clamp = (min, value, max) => Math.min(Math.max(value, min), max);
    for (const viewport of [{ width: 1280, height: 900 }, { width: 1280, height: 600 }, { width: 390, height: 844 }, { width: 390, height: 600 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(longNote);
      await page.mouse.move(0, 0);
      // Help collapsed (the default): the editor's full default height.
      const { height } = await editorFacts(t);
      const before = clamp(16 * rem, 0.55 * viewport.height, 36 * rem);
      expect(height, label).toBeCloseTo(clamp(18 * rem, 0.62 * viewport.height, 40 * rem), 0);
      expect(height - before, label).toBeGreaterThanOrEqual(30);
      // The dialog still fits the viewport, and the note scrolls inside the editor.
      expect((await t.dialog.boundingBox()).height, label).toBeLessThanOrEqual(viewport.height);
      await t.editor.click();
      await page.keyboard.press('Control+End');
      await expect.poll(() => t.dialog.locator('#content-editor .cm-scroller').evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
      // With help open, a topic of another height moves the source's top edge,
      // but the scrolled note's text stays where it is on screen.
      await page.keyboard.press('Control+Home');
      await t.dialog.locator('#content-editor').evaluate((host) => {
        host.shadowRoot.querySelector('.cm-scroller').scrollTop = 900;
      });
      const h = help(t);
      await h.expand();
      await h.choose('bold');
      const lineY = () => t.dialog.locator('#content-editor').evaluate((host) => {
        const lines = [...host.shadowRoot.querySelectorAll('.cm-line')];
        const scroller = host.shadowRoot.querySelector('.cm-scroller').getBoundingClientRect();
        const line = lines.find((node) => node.getBoundingClientRect().top > scroller.top + 120);
        return { text: line.textContent, y: line.getBoundingClientRect().top };
      });
      const steady = await lineY();
      await h.choose('codeBlock');
      const moved = await t.dialog.locator('#content-editor').evaluate((host, text) => {
        const line = [...host.shadowRoot.querySelectorAll('.cm-line')].find((node) => node.textContent === text);
        return line.getBoundingClientRect().top;
      }, steady.text);
      expect(Math.abs(moved - steady.y), label).toBeLessThanOrEqual(1);
      await h.toggle.click();
      // Save and Connections remain reachable.
      await t.dialog.locator('#note-projects-form summary').scrollIntoViewIfNeeded();
      await expect(t.dialog.locator('#note-projects-form summary')).toBeInViewport();
      await t.save.scrollIntoViewIfNeeded();
      await expect(t.save).toBeInViewport();
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// ── UX-WP01-F6-F1: dynamic help resizing never moves a pointer's target ──
const F6F1_SHORT = [
  'Plain words **Bold here** end.',
  '```js',
  'const total = 1;',
  'const more = 2;',
  '```',
  'Last plain line.',
].join('\n');
const F6F1_WRAP = 'a long run of plain words that wraps across the width of the editor, again and again, so one line of source takes several rows on screen';
const F6F1_LONG = [
  ...Array.from({ length: 14 }, (_, index) => `Opening line ${index + 1}, ${F6F1_WRAP}.`),
  'Middle **Bold words** here.',
  '```js',
  'const total = 1;',
  'const more = 2;',
  '```',
  `After code, ${F6F1_WRAP}.`,
  'Last plain line.',
].join('\n');
const f6f1Note = (t, content) => t.noteService.createNote({
  chapterId: t.chapter.id, title: 'Resizing Page', content, projectIds: [t.project.id],
});
const frames = (page, count = 3) => page.evaluate((n) => new Promise((resolve) => {
  let left = n;
  const step = () => {
    left -= 1;
    if (left <= 0) resolve();
    else requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}), count);
// The document position CodeMirror gives a point, and where a character is on screen.
const sourceAt = (t, point) => t.dialog.locator('#note-form').evaluate((form, p) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  return view.posAtCoords(p);
}, point);
const charTop = (t, needle, at = 0) => t.dialog.locator('#note-form').evaluate((form, [text, offset]) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  return view.coordsForChar(view.state.doc.toString().indexOf(text) + offset)?.top ?? null;
}, [needle, at]);
const mainRange = (t) => t.dialog.locator('#note-form').evaluate((form) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const { anchor, head } = view.state.selection.main;
  return { anchor, head, ranges: view.state.selection.ranges.length };
});
const scrollerTop = (t) => t.dialog.locator('#content-editor').evaluate((host) => host.shadowRoot.querySelector('.cm-scroller').scrollTop);
// The help body's height and retained floor, its unused space below the
// current topic, and whether the caret's line is in view.
const helpFit = (t) => t.dialog.locator('#note-form').evaluate((form) => {
  const host = form.querySelector('#content-editor');
  const strip = form.closest('dialog').querySelector('.notes-cm-help');
  const body = strip.querySelector('.notes-cm-help-body');
  const current = strip.querySelector('.notes-cm-help-topic[data-current]');
  const box = (node) => node.getBoundingClientRect();
  const parts = [...current.children].map(box);
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const caret = view.coordsAtPos(view.state.selection.main.head);
  const scroller = box(view.scrollDOM);
  return {
    height: box(body).height,
    floor: body.style.minHeight,
    blank: box(body).bottom - parseFloat(getComputedStyle(body).paddingBottom)
      - Math.max(box(strip.querySelector('.notes-cm-help-dropdown summary')).bottom, ...parts.map((part) => part.bottom)),
    caretShown: Boolean(caret) && caret.top >= scroller.top - 0.5 && caret.bottom <= scroller.bottom + 0.5,
  };
});
// Opens the note with help expanded, the caret in its Bold (a click, so the
// dialog's entry scroll is done), and the pointer resting on that Bold.
// The caret put in Bold by a click; the pointer leaves, so the help fits
// Bold alone, then comes straight back to rest on it.
const restOnBold = async (page, t, h, bold) => {
  await clickSource(page, t, bold, 2);
  await scrollSettled(t);
  await page.mouse.move(0, 0);
  await expectHelp(h, 'bold');
  await expect.poll(async () => (await helpFit(t)).blank).toBeLessThanOrEqual(1);
  // Straight there, crossing no other source on the way.
  const point = await sourcePoint(t, bold, 3);
  await page.mouse.move(point.x, point.y);
  await expectHelp(h, 'bold');
  await frames(page);
};
const f6f1Open = async (page, t, note, bold) => {
  await t.visit();
  await t.open(note);
  await page.mouse.move(0, 0);
  const h = help(t);
  await h.expand();
  await restOnBold(page, t, h, bold);
  return h;
};

// UX-WP01-F6-F2: the current topic's panel as a resting pointer holds it: the
// hold, how much of the topic it keeps out of view, whether the topic's end
// can be scrolled to, and whether the Topic dropdown is still the visible
// thing at its own place.
const panelHold = (t) => t.dialog.locator('.notes-cm-help').evaluate((strip) => {
  const panel = strip.querySelector('.notes-cm-help-topic[data-current]');
  const summary = strip.querySelector('.notes-cm-help-dropdown summary').getBoundingClientRect();
  const hidden = panel.scrollHeight - panel.clientHeight;
  const before = panel.scrollTop;
  panel.scrollTop = panel.scrollHeight;
  const last = panel.lastElementChild.getBoundingClientRect();
  const end = panel.getBoundingClientRect();
  const endReachable = last.bottom <= end.bottom + 1;
  panel.scrollTop = before;
  const hit = document.elementFromPoint((summary.left + summary.right) / 2, (summary.top + summary.bottom) / 2);
  return {
    held: panel.hasAttribute('data-held'),
    maxHeight: panel.style.maxHeight,
    overflowY: getComputedStyle(panel).overflowY,
    hidden,
    endReachable,
    pickerShown: Boolean(hit?.closest('.notes-cm-help-dropdown')),
  };
});
// Natural: no hold, nothing retained, and the topic shown whole.
const expectNaturalHelp = async (t, message) => {
  await expect.poll(async () => (await panelHold(t)).held, message).toBe(false);
  const hold = await panelHold(t);
  expect(hold.maxHeight, message).toBe('');
  expect(hold.hidden, message).toBeLessThanOrEqual(1);
  const fit = await helpFit(t);
  expect(fit.floor, message).toBe('');
  expect(fit.blank, message).toBeLessThanOrEqual(1);
  expect(fit.blank, message).toBeGreaterThanOrEqual(-1);
  return fit;
};
const lineRange = (t, needle) => t.dialog.locator('#note-form').evaluate((form, text) => {
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const line = view.state.doc.lineAt(view.state.doc.toString().indexOf(text));
  return { from: line.from, to: line.to };
}, needle);
const F6F2_SHORT = [
  'Plain words **Bold here** end.',
  '```js',
  'const total = 1;',
  'const more = 2;',
  '```',
  '| Name | Role |',
  '| --- | --- |',
  '| Ada | Writer |',
  'Last plain line.',
].join('\n');

test('UX-WP01-F6-F2: on a short note, hover help shows at once, held so no source text moves, now or later', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    // No internal scroll room: compensation is impossible.
    expect(await t.dialog.locator('#content-editor').evaluate((host) => {
      const scroller = host.shadowRoot.querySelector('.cm-scroller');
      return scroller.scrollHeight - scroller.clientHeight;
    })).toBeLessThanOrEqual(1);
    const boldHeight = (await helpFit(t)).height;
    expect((await panelHold(t)).held).toBe(false);

    for (const [needle, offset, topic, detail] of [['const more', 3, 'codeBlock', 'Language: JavaScript'], ['Ada', 1, 'table', '']]) {
      await restOnBold(page, t, h, 'Bold here');
      // The intended position and its coordinates, recorded once.
      const target = await sourcePoint(t, needle, offset);
      const intended = await sourceAt(t, target);
      const top = await charTop(t, needle, offset);
      // Hovering alone shows the right help, and nothing in the source moves.
      await page.mouse.move(target.x, target.y, { steps: 3 });
      await expectHelp(h, topic, detail, needle);
      await frames(page);
      expect(await charTop(t, needle, offset), needle).toBeCloseTo(top, 1);
      expect((await helpFit(t)).height, needle).toBeCloseTo(boldHeight, 1);
      const hold = await panelHold(t);
      expect(hold, needle).toMatchObject({ held: true, overflowY: 'auto', endReachable: true, pickerShown: true });
      expect(hold.hidden, needle).toBeGreaterThan(10);
      console.log(`F6-F2 ${topic}: held at ${boldHeight.toFixed(1)}px, ${hold.hidden}px scrollable within the topic`);
      // Longer than the superseded 500ms settling: still nothing moves.
      await page.waitForTimeout(700);
      expect(await charTop(t, needle, offset), needle).toBeCloseTo(top, 1);
      expect(await shownHelp(h), needle).toEqual({ topic, detail });
      expect((await helpFit(t)).height, needle).toBeCloseTo(boldHeight, 1);
      // Two clicks at the same, never recalculated, coordinates.
      await page.mouse.click(target.x, target.y);
      expect(await mainRange(t), needle).toEqual({ anchor: intended, head: intended, ranges: 1 });
      await page.waitForTimeout(700);
      expect(await charTop(t, needle, offset), needle).toBeCloseTo(top, 1);
      await page.mouse.click(target.x, target.y);
      expect(await mainRange(t), needle).toEqual({ anchor: intended, head: intended, ranges: 1 });
      await page.waitForTimeout(700);
      expect(await mainRange(t), needle).toEqual({ anchor: intended, head: intended, ranges: 1 });
      expect(await charTop(t, needle, offset), needle).toBeCloseTo(top, 1);
    }

    // Double and triple clicks on arrival select what was aimed at.
    await restOnBold(page, t, h, 'Bold here');
    const word = await sourcePoint(t, 'const total', 2);
    const { from: wordAt } = await lineRange(t, 'const total');
    await page.mouse.move(word.x, word.y, { steps: 3 });
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    await page.mouse.dblclick(word.x, word.y);
    expect(await mainRange(t)).toEqual({ anchor: wordAt, head: wordAt + 5, ranges: 1 });
    await page.waitForTimeout(700);
    await page.mouse.click(word.x, word.y, { clickCount: 3 });
    const line = await lineRange(t, 'const total');
    const tripled = await mainRange(t);
    expect(tripled.anchor).toBe(line.from);
    expect([line.to, line.to + 1]).toContain(tripled.head);
    expect(tripled.ranges).toBe(1);

    // A drag from the code block across the table into ordinary text.
    await restOnBold(page, t, h, 'Bold here');
    const from = await sourcePoint(t, 'const total', 2);
    const to = await sourcePoint(t, 'Last plain', 4);
    const fromPos = await sourceAt(t, from);
    const toPos = await sourceAt(t, to);
    await page.mouse.move(from.x, from.y, { steps: 3 });
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    await page.mouse.down();
    await page.mouse.move(to.x, to.y, { steps: 6 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: fromPos, head: toPos, ranges: 1 });
    await page.waitForTimeout(700);
    expect(await mainRange(t)).toEqual({ anchor: fromPos, head: toPos, ranges: 1 });

    expect(await t.markdown()).toBe(F6F2_SHORT);
    expect((await sourceHistory(t)).undo).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F6-F1: on a long note, scrolling keeps the text in place; where it only partly can, the rest is held', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F1_LONG);
    await page.setViewportSize({ width: 1280, height: 720 });
    let h = await f6f1Open(page, t, note, 'Bold words');
    const boldHeight = (await helpFit(t)).height;
    // Full compensation: the code block's help shows at once and nothing moves,
    // a wrapped line's later rows included.
    const target = await sourcePoint(t, 'const more', 3);
    const intended = await sourceAt(t, target);
    const tops = [await charTop(t, 'const more', 3), await charTop(t, 'After code', 120)];
    const scrolled = await scrollerTop(t);
    await page.mouse.move(target.x, target.y, { steps: 3 });
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    await frames(page);
    const grown = (await helpFit(t)).height - boldHeight;
    expect(grown).toBeGreaterThan(10);
    expect((await panelHold(t)).held).toBe(false);
    expect(await scrollerTop(t) - scrolled).toBeCloseTo(grown, 0);
    expect(await charTop(t, 'const more', 3)).toBeCloseTo(tops[0], 0);
    expect(await charTop(t, 'After code', 120)).toBeCloseTo(tops[1], 0);
    await page.mouse.down();
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: intended, head: intended, ranges: 1 });
    // The wheel still scrolls the note and selects nothing.
    const wheeled = await scrollerTop(t);
    await page.mouse.wheel(0, 120);
    await expect.poll(() => scrollerTop(t)).toBeGreaterThan(wheeled);
    expect(await mainRange(t)).toEqual({ anchor: intended, head: intended, ranges: 1 });
    await t.close.click();
    await expect(t.dialog).toBeHidden();

    // Partial compensation: narrow, and scrolled to the note's end, only the
    // height the editor gives up (it stops at its minimum) can be scrolled.
    // (The caret's Bold line stays well below the top: it sets no limit.)
    await page.setViewportSize({ width: 390, height: 460 });
    const tail = [
      ...Array.from({ length: 14 }, (_, index) => `Opening line ${index + 1}, ${F6F1_WRAP}.`),
      '```js', 'const total = 1;', 'const more = 2;', '```', 'Then **Bold words** here.', 'Last plain line.',
    ].join('\n');
    const tailNote = f6f1Note(t, tail);
    h = await f6f1Open(page, t, tailNote, 'Bold words');
    await page.mouse.move(0, 0);
    await t.dialog.locator('#content-editor').evaluate((host) => {
      host.scrollIntoView({ block: 'end' });
      const scroller = host.shadowRoot.querySelector('.cm-scroller');
      scroller.scrollTop = scroller.scrollHeight - scroller.clientHeight;
    });
    await frames(page);
    const narrowBoldPoint = await sourcePoint(t, 'Bold words', 4);
    await page.mouse.move(narrowBoldPoint.x, narrowBoldPoint.y);
    await frames(page);
    await expectHelp(h, 'bold');
    await frames(page);
    const narrowBold = (await helpFit(t)).height;
    const settledTop = await scrollerTop(t);
    const narrowTarget = await sourcePoint(t, 'const more', 3);
    expect(await scrollerTop(t)).toBe(settledTop);
    // What scrolling could absorb: the note's own room left, plus the height
    // the editor gives up before reaching its 10rem minimum.
    const editorRoom = await t.dialog.locator('#content-editor').evaluate((host) => {
      const scroller = host.shadowRoot.querySelector('.cm-scroller');
      return scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop
        + host.getBoundingClientRect().height - 160;
    });
    const narrowIntended = await sourceAt(t, narrowTarget);
    const narrowTop = await charTop(t, 'const more', 3);
    await page.mouse.move(narrowTarget.x, narrowTarget.y, { steps: 3 });
    // The right help at once: it grows by what scrolling absorbs, the rest held.
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    await frames(page);
    const partial = (await helpFit(t)).height - narrowBold;
    const hold = await panelHold(t);
    expect(hold).toMatchObject({ held: true, endReachable: true, pickerShown: true });
    expect(hold.hidden).toBeGreaterThan(5);
    expect(partial).toBeGreaterThan(editorRoom - 1.5);
    expect(partial).toBeLessThanOrEqual(editorRoom + 0.5);
    expect(await scrollerTop(t) - settledTop).toBeCloseTo(partial, 0);
    expect(await charTop(t, 'const more', 3)).toBeCloseTo(narrowTop, 0);
    console.log(`F6-F2 partial: room ${editorRoom.toFixed(2)}px, grew ${partial.toFixed(2)}px, held back ${hold.hidden}px`);
    await page.waitForTimeout(700);
    expect(await charTop(t, 'const more', 3)).toBeCloseTo(narrowTop, 0);
    await page.mouse.click(narrowTarget.x, narrowTarget.y);
    expect(await mainRange(t)).toEqual({ anchor: narrowIntended, head: narrowIntended, ranges: 1 });
    await page.waitForTimeout(700);
    await page.mouse.click(narrowTarget.x, narrowTarget.y);
    expect(await mainRange(t)).toEqual({ anchor: narrowIntended, head: narrowIntended, ranges: 1 });
    expect(await charTop(t, 'const more', 3)).toBeCloseTo(narrowTop, 0);
    // Leaving lets the help take the topic's own height, the caret kept in view.
    await page.mouse.move(0, 0);
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    const fit = await expectNaturalHelp(t);
    expect(fit.height - narrowBold).toBeGreaterThan(editorRoom + 5);
    expect(fit.caretShown).toBe(true);
    expect(await t.markdown()).toBe(tail);
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F1: keys and typing fit the help to its topic under a resting pointer; moving the pointer restores hover help', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F1_LONG);
    for (const viewport of [{ width: 1280, height: 720 }, { width: 390, height: 844 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      const h = await f6f1Open(page, t, note, 'Bold words');
      // A tall code block topic, then the shorter Bold, the pointer resting there.
      await hoverSource(page, t, 'const total', 3);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript', label);
      await hoverSource(page, t, 'Bold words', 2);
      await expectHelp(h, 'bold', '', label);
      await frames(page);
      const retained = await helpFit(t);
      expect(retained.blank, label).toBeGreaterThan(20);
      const before = await mainRange(t);

      // Keyboard navigation releases the retained height at once.
      await page.keyboard.press('ArrowRight');
      await frames(page);
      let fit = await helpFit(t);
      expect(fit.blank, label).toBeLessThanOrEqual(1);
      expect(fit.floor, label).toBe('');
      expect(fit.caretShown, label).toBe(true);
      expect(await mainRange(t), label).toEqual({ anchor: before.head + 1, head: before.head + 1, ranges: 1 });
      await expectHelp(h, 'bold', '', label);
      // Typing keeps it fitted; a passive view update restores nothing.
      await page.keyboard.type('x');
      await passiveViewUpdate(t);
      await page.waitForTimeout(150);
      fit = await helpFit(t);
      expect(fit.blank, label).toBeLessThanOrEqual(1);
      expect(fit.caretShown, label).toBe(true);
      expect(retained.blank - fit.blank, label).toBeGreaterThan(20);
      console.log(`F6-F1 ${label}: retained blank ${retained.blank.toFixed(1)}px -> ${fit.blank.toFixed(1)}px after keys`);

      // A deliberate movement returns hover help (and its growth).
      await hoverSource(page, t, 'const total', 5);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript', label);
      await page.keyboard.press('Control+z');
      expect(await t.markdown(), label).toBe(F6F1_LONG);
      await t.close.click();
      await expect(t.confirmation).toBeHidden();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F2: a held topic takes its own height when leaving, keys, typing, a chosen topic, collapsing or the editor end the pointer’s hold', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const boldHeight = (await helpFit(t)).height;
    const toCode = async () => {
      await restOnBold(page, t, h, 'Bold here');
      await hoverSource(page, t, 'const more', 3);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript');
      await frames(page);
      expect((await panelHold(t)).held).toBe(true);
      expect((await helpFit(t)).height).toBeCloseTo(boldHeight, 1);
    };

    // Leaving: the caret's help, at its own height.
    await toCode();
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');
    await expectNaturalHelp(t, 'leaving');
    expect((await helpFit(t)).height).toBeCloseTo(boldHeight, 1);

    // Keyboard navigation: the caret's help, the code block's own height gone.
    await toCode();
    const before = await mainRange(t);
    await page.keyboard.press('ArrowRight');
    await expectHelp(h, 'bold');
    let fit = await expectNaturalHelp(t, 'keys');
    expect(fit.caretShown).toBe(true);
    expect(await mainRange(t)).toEqual({ anchor: before.head + 1, head: before.head + 1, ranges: 1 });

    // Typing.
    await toCode();
    await page.keyboard.type('x');
    await expectHelp(h, 'bold');
    fit = await expectNaturalHelp(t, 'typing');
    expect(fit.caretShown).toBe(true);
    await page.keyboard.press('Control+z');
    expect(await t.markdown()).toBe(F6F2_SHORT);

    // A topic chosen by keyboard, the pointer resting on the code block.
    await toCode();
    await h.trigger.focus();
    await page.keyboard.press('Enter');
    await expect(h.dropdown).toHaveAttribute('open', '');
    await page.keyboard.press('Tab');
    await page.keyboard.press('ArrowDown');
    await expect(h.dropdown).not.toHaveAttribute('open', '');
    const chosen = await shownHelp(h);
    expect(chosen.topic).not.toBe('codeBlock');
    await expectNaturalHelp(t, 'chosen topic');
    await page.waitForTimeout(700);
    expect(await shownHelp(h)).toEqual(chosen);

    // Collapsing by keyboard, the pointer still resting on the code block.
    await toCode();
    await h.toggle.focus();
    await page.keyboard.press('Enter');
    await expect(h.body).toBeHidden();
    expect((await panelHold(t)).held).toBe(false);
    expect((await helpFit(t)).floor).toBe('');
    // Opened with the pointer away, the topic shown is whole.
    await page.mouse.move(0, 0);
    await page.keyboard.press('Enter');
    await expect(h.body).toBeVisible();
    await expectNaturalHelp(t, 'collapsed and opened');

    // Destroyed while held: nothing runs afterwards (a page error would fail
    // withProject), and the removed strip is left as it was.
    await toCode();
    const strip = await h.strip.elementHandle();
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.waitForTimeout(700);
    expect(await strip.evaluate((node) => ({
      connected: node.isConnected,
      topic: node.querySelector('.notes-cm-help-topic[data-current]').dataset.topic,
    }))).toEqual({ connected: false, topic: 'codeBlock' });
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F2: a new baseline drops retained and held height and the pointer’s hold, at desktop and narrow widths', async ({ page }) => {
  await withProject(page, async (t) => {
    const long = f6f1Note(t, F6F1_LONG);
    const short = f6f1Note(t, F6F2_SHORT);
    const baseline = async (content) => t.dialog.locator('#note-form').evaluate((form, value) => {
      form.__creatorCrateNotesEditor.resetMarkdown(value);
    }, content);
    const geometry = () => t.dialog.locator('.notes-cm-help').evaluate((strip) => ({
      body: strip.querySelector('.notes-cm-help-body').getBoundingClientRect().height,
      editor: strip.closest('form').querySelector('#content-editor').getBoundingClientRect().height,
    }));
    for (const viewport of [{ width: 1280, height: 720 }, { width: 390, height: 844 }]) {
      const label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);

      // Retained height: the code block's help, then Bold's, the pointer resting.
      let h = await f6f1Open(page, t, long, 'Bold words');
      await hoverSource(page, t, 'const total', 3);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript', label);
      await hoverSource(page, t, 'Bold words', 2);
      await expectHelp(h, 'bold', '', label);
      await frames(page);
      const retained = await helpFit(t);
      expect(retained.blank, label).toBeGreaterThan(5);
      await baseline(F6F1_LONG);
      await expectHelp(h, 'general', '', label);
      let fit = await expectNaturalHelp(t, `${label} retained`);
      console.log(`F6-F2 ${label}: baseline blank ${retained.blank.toFixed(1)}px -> ${fit.blank.toFixed(1)}px`);
      // The resting pointer brings nothing back, now or later.
      let settled = await geometry();
      await page.waitForTimeout(700);
      expect(await geometry(), label).toEqual(settled);
      expect(await shownHelp(h), label).toEqual({ topic: 'general', detail: '' });
      // Moving it again is a new use of the source.
      await hoverSource(page, t, 'Bold words', 4);
      await expectHelp(h, 'bold', '', label);
      expect(await t.markdown(), label).toBe(F6F1_LONG);
      await t.close.click();
      await expect(t.dialog).toBeHidden();

      // Held height: a short note, the pointer resting on its code block.
      h = await f6f1Open(page, t, short, 'Bold here');
      await hoverSource(page, t, 'const more', 3);
      await expectHelp(h, 'codeBlock', 'Language: JavaScript', label);
      await frames(page);
      expect((await panelHold(t)).held, label).toBe(true);
      await baseline(F6F2_SHORT);
      await expectHelp(h, 'general', '', label);
      fit = await expectNaturalHelp(t, `${label} held`);
      settled = await geometry();
      await page.waitForTimeout(700);
      expect(await geometry(), label).toEqual(settled);
      expect(await shownHelp(h), label).toEqual({ topic: 'general', detail: '' });
      expect((await sourceHistory(t)).undo, label).toBe(false);
      expect(await t.markdown(), label).toBe(F6F2_SHORT);
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
  });
});

// ── UX-WP01-F6-F3: entering help keeps the hovered topic; a drag keeps its hold ──
// Notes that open with the construct, so a pointer can go from it straight
// up into the help with no other source between them (text crossed on the
// way would show its own help, as hovering it always does).
const F6F3_CODE = [
  '```js',
  'const total = 1;',
  'const more = 2;',
  '```',
  'Plain words **Bold here** end.',
  'Last plain line.',
].join('\n');
const F6F3_TABLE = [
  '| Name | Role |',
  '| --- | --- |',
  '| Ada | Writer |',
  'Plain words **Bold here** end.',
  'Last plain line.',
].join('\n');
// The point straight above `from`, just inside the help strip's lower edge.
const helpEntryPoint = (t, from) => t.dialog.locator('.notes-cm-help-body').evaluate((body, x) => ({
  x, y: body.getBoundingClientRect().bottom - 4,
}), from.x);
// Whether the current topic is whole and its end can be read where it is.
const helpReadable = (t) => t.dialog.locator('.notes-cm-help').evaluate((strip) => {
  const panel = strip.querySelector('.notes-cm-help-topic[data-current]');
  const last = panel.lastElementChild.getBoundingClientRect();
  const hit = document.elementFromPoint(last.left + 4, (last.top + last.bottom) / 2);
  return {
    whole: panel.scrollHeight - panel.clientHeight <= 1 && !panel.hasAttribute('data-held'),
    endShown: Boolean(hit && panel.lastElementChild.contains(hit)),
  };
});

test('UX-WP01-F6-F3: moving from hovered source into help keeps that topic, whole and readable, until another authority takes over', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const codeNote = f6f1Note(t, F6F3_CODE);
    const tableNote = f6f1Note(t, F6F3_TABLE);
    let h = null;
    let boldHeight = 0;
    let label = '';
    const open = async (note) => {
      h = await f6f1Open(page, t, note, 'Bold here');
      boldHeight = (await helpFit(t)).height;
    };
    const hoverThenEnter = async (needle, offset, topic, detail) => {
      await restOnBold(page, t, h, 'Bold here');
      const from = await sourcePoint(t, needle, offset);
      await page.mouse.move(from.x, from.y, { steps: 3 });
      await expectHelp(h, topic, detail, `${label} ${needle}`);
      await frames(page);
      expect((await panelHold(t)).held, `${label} ${needle} held`).toBe(true);
      expect((await helpFit(t)).height, `${label} ${needle}`).toBeCloseTo(boldHeight, 1);
      // Straight up out of the source, across its frame and the shadow
      // root's edge, into the help.
      const into = await helpEntryPoint(t, from);
      await page.mouse.move(into.x, into.y, { steps: 8 });
      await frames(page);
      await expectHelp(h, topic, detail, `${label} ${needle} in help`);
      // Released: the topic takes its own height and reads to its end.
      const fit = await expectNaturalHelp(t, `${label} ${needle} in help`);
      expect(fit.height - boldHeight, `${label} ${needle}`).toBeGreaterThan(10);
      await t.dialog.locator('.notes-cm-help-topic[data-current]').evaluate((panel) => panel.lastElementChild.scrollIntoView({ block: 'nearest' }));
      expect(await helpReadable(t), `${label} ${needle}`).toEqual({ whole: true, endShown: true });
      // Moving about inside the help, and resting there, keeps it.
      const box = await h.body.boundingBox();
      await page.mouse.move(box.x + box.width / 3, box.y + box.height / 2, { steps: 4 });
      await page.waitForTimeout(300);
      expect(await shownHelp(h), `${label} ${needle}`).toEqual({ topic, detail });
      console.log(`F6-F3 ${label} ${topic}: held at ${boldHeight.toFixed(1)}px, read whole at ${fit.height.toFixed(1)}px`);
    };
    const code = () => hoverThenEnter('const more', 3, 'codeBlock', 'Language: JavaScript');
    const table = () => hoverThenEnter('Ada', 1, 'table', '');
    for (const viewport of [{ width: 1280, height: 720 }, { width: 390, height: 844 }]) {
      label = `${viewport.width}x${viewport.height}`;
      await page.setViewportSize(viewport);
      await open(codeNote);

      await code();
      // Returning to the source: the source speaks again.
      await hoverSource(page, t, 'Last plain', 3);
      await expectHelp(h, 'bold', '', `${label} back to source`);

      // The Topic dropdown, from the help, picks another topic.
      await code();
      await h.trigger.click();
      await expect(h.dropdown).toHaveAttribute('open', '');
      await h.option('link').scrollIntoViewIfNeeded();
      await h.option('link').click();
      await expectHelp(h, 'link', '', `${label} chosen`);
      await page.waitForTimeout(300);
      expect(await shownHelp(h), label).toEqual({ topic: 'link', detail: '' });

      // A toolbar control takes over, and leaving it does not bring the
      // retained topic back.
      await code();
      await t.dialog.locator('.notes-cm-button[data-notes-help="italic"]').hover();
      await expectHelp(h, 'italic', '', `${label} toolbar`);
      await page.mouse.move(0, 0);
      await expectHelp(h, 'bold', '', `${label} after toolbar`);

      // Keys in the source (focus is there) take over from the help.
      await code();
      const before = await mainRange(t);
      await page.keyboard.press('ArrowRight');
      await expectHelp(h, 'bold', '', `${label} keys`);
      expect(await mainRange(t), label).toEqual({ anchor: before.head + 1, head: before.head + 1, ranges: 1 });

      // Collapsing, then opening with the pointer away, shows the caret's topic.
      await code();
      await h.toggle.click();
      await expect(h.body).toBeHidden();
      await page.mouse.move(0, 0);
      await h.toggle.click();
      await expect(h.body).toBeVisible();
      await expectHelp(h, 'bold', '', `${label} reopened`);
      expect(await t.markdown(), label).toBe(F6F3_CODE);
      await t.close.click();
      await expect(t.dialog).toBeHidden();

      await open(tableNote);
      await table();
      // Leaving the editor and help altogether falls back.
      await page.mouse.move(0, 0, { steps: 4 });
      await expectHelp(h, 'bold', '', `${label} left`);
      // A new baseline sets the retained topic aside.
      await table();
      await t.dialog.locator('#note-form').evaluate((form, value) => form.__creatorCrateNotesEditor.resetMarkdown(value), F6F3_TABLE);
      await expectHelp(h, 'general', '', `${label} baseline`);
      await page.mouse.move(0, 0);
      expect(await t.markdown(), label).toBe(F6F3_TABLE);
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }

    // Destroyed while retained: nothing runs afterwards (a page error would
    // fail withProject).
    await open(codeNote);
    await code();
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.mouse.move(0, 0, { steps: 3 });
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('UX-WP01-F6-F3: a drag that leaves the source keeps its held help until the gesture ends, and selects what was aimed at', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const boldHeight = (await helpFit(t)).height;
    // The reviewer's reproduction: from inside the code block, pressed, out
    // past the source's left edge and back to the intended end. Positions and
    // coordinates are recorded once, before the drag, and never recalculated.
    const startDrag = async () => {
      await restOnBold(page, t, h, 'Bold here');
      const from = await sourcePoint(t, 'const total', 2);
      const to = await sourcePoint(t, 'const more', 3);
      const positions = { from: await sourceAt(t, from), to: await sourceAt(t, to) };
      const top = await charTop(t, 'const more', 3);
      await page.mouse.move(from.x, from.y, { steps: 3 });
      await expectHelp(h, 'codeBlock', 'Language: JavaScript');
      await frames(page);
      expect((await panelHold(t)).held).toBe(true);
      await page.mouse.down();
      const box = await t.dialog.locator('#content-editor').boundingBox();
      await page.mouse.move(box.x - 24, (from.y + to.y) / 2, { steps: 4 });
      await frames(page, 4);
      // Still pressed outside: nothing about the source has moved.
      expect((await panelHold(t)).held, 'outside while pressed').toBe(true);
      expect((await helpFit(t)).height, 'outside while pressed').toBeCloseTo(boldHeight, 1);
      expect(await charTop(t, 'const more', 3), 'outside while pressed').toBeCloseTo(top, 1);
      return { from, to, positions, top };
    };

    // Leave, re-enter at the recorded end, release inside.
    const drag = await startDrag();
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    expect(await charTop(t, 'const more', 3), 're-entered').toBeCloseTo(drag.top, 1);
    await page.mouse.up();
    console.log(`F6-F3 drag: intended ${drag.positions.from}-${drag.positions.to}, got ${JSON.stringify(await mainRange(t))}`);
    expect(await mainRange(t)).toEqual({ anchor: drag.positions.from, head: drag.positions.to, ranges: 1 });
    await page.waitForTimeout(400);
    expect(await mainRange(t)).toEqual({ anchor: drag.positions.from, head: drag.positions.to, ranges: 1 });
    expect(await charTop(t, 'const more', 3)).toBeCloseTo(drag.top, 1);
    // Released inside, the pointer still speaks for the source; leaving then
    // ends the hold as usual: nothing is retained for good.
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'left after an inside release');

    // Released outside the source: the hold ends once the gesture does.
    const outsideDrag = await startDrag();
    await page.mouse.up();
    await expectNaturalHelp(t, 'released outside');
    expect((await mainRange(t)).anchor).toBe(outsideDrag.positions.from);

    // SYNTHETIC pointercancel: CodeMirror's mouse selection goes on, and so
    // does the hold (UX-WP01-F6-F5), until the release ends both.
    const cancelled = await startDrag();
    await page.evaluate(() => document.dispatchEvent(new PointerEvent('pointercancel', { isPrimary: true, pointerType: 'mouse', bubbles: true })));
    await frames(page, 4);
    expect((await panelHold(t)).held, 'cancelled while pressed').toBe(true);
    expect(await charTop(t, 'const more', 3), 'cancelled while pressed').toBeCloseTo(cancelled.top, 1);
    await page.mouse.up();
    await expectNaturalHelp(t, 'cancelled then released');

    // An ordinary drag entirely within the source.
    await restOnBold(page, t, h, 'Bold here');
    const from = await sourcePoint(t, 'const total', 2);
    const to = await sourcePoint(t, 'Ada', 1);
    const fromPos = await sourceAt(t, from);
    const toPos = await sourceAt(t, to);
    await page.mouse.move(from.x, from.y, { steps: 3 });
    await expectHelp(h, 'codeBlock', 'Language: JavaScript');
    await page.mouse.down();
    await page.mouse.move(to.x, to.y, { steps: 6 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: fromPos, head: toPos, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after an inside drag');

    // Destroyed mid-gesture, outside the source: nothing runs afterwards.
    await startDrag();
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(0);
  });
});

// ── UX-WP01-F6-F4: every help geometry change waits for the selection gesture ──
// The help's geometry, and the source's frame below it: what the help can
// move. CodeMirror's own autoscroll moves the text within that frame instead
// (scrollTop), which is the selection following the pointer, not the help.
const gestureGeometry = (t) => t.dialog.locator('#note-form').evaluate((form) => {
  const strip = form.closest('dialog').querySelector('.notes-cm-help');
  const view = form.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const panel = strip.querySelector('.notes-cm-help-topic[data-current]');
  return {
    topic: panel.dataset.topic,
    held: panel.hasAttribute('data-held'),
    helpHeight: strip.querySelector('.notes-cm-help-body').getBoundingClientRect().height,
    frameTop: view.scrollDOM.getBoundingClientRect().top,
    scrollTop: view.scrollDOM.scrollTop,
  };
});
// Starts a press inside the code block on the F6-F2 short note, with its
// topic held to Bold's height. Positions and coordinates are recorded once,
// before the press, and never recalculated.
const f6f4Press = async (page, t, h) => {
  await restOnBold(page, t, h, 'Bold here');
  const from = await sourcePoint(t, 'const total', 2);
  const to = await sourcePoint(t, 'const more', 3);
  const positions = { from: await sourceAt(t, from), to: await sourceAt(t, to) };
  await page.mouse.move(from.x, from.y, { steps: 3 });
  await expectHelp(h, 'codeBlock', 'Language: JavaScript');
  await frames(page);
  const before = await gestureGeometry(t);
  expect(before.held, 'held before the press').toBe(true);
  await page.mouse.down();
  return { from, to, positions, before };
};
// The protection still in force: the topic, its hold and height, and the
// source's frame are all where they were when the press began.
const expectProtected = async (t, before, message) => {
  const now = await gestureGeometry(t);
  // Soft, so a failing run still reports the selection the drag made.
  expect.soft(now.topic, message).toBe('codeBlock');
  expect.soft(now.held, message).toBe(true);
  expect.soft(now.helpHeight, message).toBeCloseTo(before.helpHeight, 1);
  expect.soft(now.frameTop, message).toBeCloseTo(before.frameTop, 1);
  if (Math.abs(now.frameTop - before.frameTop) > 0.5) console.log(`F6-F4 ${message}: source frame moved ${(now.frameTop - before.frameTop).toFixed(2)}px`);
  return now;
};

test('UX-WP01-F6-F4: a drag crossing the toolbar keeps the help still, selects what was aimed at, then toolbar help resumes', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const table = t.dialog.locator('.notes-cm-button[data-notes-help="table"]');
    const tableBox = await table.boundingBox();
    const tablePoint = { x: tableBox.x + tableBox.width / 2, y: tableBox.y + tableBox.height / 2 };

    // The reviewer's reproduction: pressed in the code block, across the
    // Table control, and back to the recorded end.
    const drag = await f6f4Press(page, t, h);
    await page.mouse.move(tablePoint.x, tablePoint.y, { steps: 6 });
    await frames(page, 4);
    expect(await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.closest('.notes-cm-button')?.dataset.notesHelp, tablePoint)).toBe('table');
    await expectProtected(t, drag.before, 'over Table while pressed');
    await page.waitForTimeout(200);
    await expectProtected(t, drag.before, 'resting over Table while pressed');
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 6 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end');
    await page.mouse.up();
    console.log(`F6-F4 toolbar: intended ${drag.positions.from}-${drag.positions.to}, got ${JSON.stringify(await mainRange(t))}`);
    expect(await mainRange(t)).toEqual({ anchor: drag.positions.from, head: drag.positions.to, ranges: 1 });
    expect(drag.positions).toEqual({ from: 39, to: 57 });
    await page.waitForTimeout(400);
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    // Released back inside: the pointer speaks for the source again.
    await expectHelp(h, 'codeBlock', 'Language: JavaScript', 'after the release');

    // Ordinary toolbar help resumes once the gesture is over.
    await table.hover();
    await expectHelp(h, 'table', '', 'toolbar hover after the gesture');
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'left the toolbar');

    // Released over the toolbar: the gesture ends there, and so does its hold.
    const over = await f6f4Press(page, t, h);
    await page.mouse.move(tablePoint.x, tablePoint.y, { steps: 6 });
    await frames(page, 2);
    await expectProtected(t, over.before, 'pressed over Table');
    await page.mouse.up();
    await expectHelp(h, 'table', '', 'released over Table');
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released over Table, then left');
    expect((await mainRange(t)).anchor).toBe(39);
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F4: the window losing focus mid-drag keeps the help held until the gesture ends; focus back, a new drag works', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    // Real window focus: Playwright otherwise tells every page it has focus.
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: false });
    await page.bringToFront();
    await page.evaluate(() => {
      window.f6f4Focus = { blurs: 0, focused: true };
      window.addEventListener('blur', (event) => {
        if (!event.isTrusted || event.target !== window) return;
        window.f6f4Focus.blurs += 1;
        window.f6f4Focus.focused = false;
      });
      window.addEventListener('focus', (event) => {
        if (event.isTrusted && event.target === window) window.f6f4Focus.focused = true;
      });
    });
    const other = await page.context().newPage();
    const focusState = () => page.evaluate(() => window.f6f4Focus);
    // This window has focus again (a trusted focus event, if it had lost it).
    const focusPage = async () => {
      await page.bringToFront();
      await expect.poll(async () => (await focusState()).focused).toBe(true);
    };
    // Another window takes focus: one more trusted window blur, here.
    const blurPage = async () => {
      const { blurs } = await focusState();
      await other.bringToFront();
      await expect.poll(focusState).toEqual({ blurs: blurs + 1, focused: false });
    };
    await focusPage();

    const drag = await f6f4Press(page, t, h);
    const box = await t.dialog.locator('#content-editor').boundingBox();
    const outside = { x: box.x - 24, y: (drag.from.y + drag.to.y) / 2 };
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 4);
    const pressedOutside = await expectProtected(t, drag.before, 'outside while pressed');
    const headBefore = (await mainRange(t)).head;

    // Another window takes focus mid-gesture: a trusted window blur.
    await blurPage();
    // CodeMirror goes on selecting (it reselects at the pointer every 50ms
    // while the pointer is outside), and the help stays held throughout.
    await page.waitForTimeout(400);
    const afterBlur = await expectProtected(t, drag.before, 'after the window blur');
    const range = await mainRange(t);
    console.log(`F6-F4 blur: anchor ${range.anchor}, head ${headBefore} -> ${range.head}, scrollTop ${pressedOutside.scrollTop} -> ${afterBlur.scrollTop}`);
    expect(range.anchor).toBe(drag.positions.from);
    // No autoscroll here (the pointer is beside the source, not above or
    // below it), so the head stays where the pointer put it.
    if (afterBlur.scrollTop === pressedOutside.scrollTop) expect(range.head).toBe(headBefore);
    // Still the same gesture: moving, pressed, to the recorded end selects it.
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end, window unfocused');
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released after the blur, then left');

    // Again, released outside the source while the window is unfocused.
    await focusPage();
    const outsideDrag = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await blurPage();
    await page.waitForTimeout(200);
    await expectProtected(t, outsideDrag.before, 'outside after the second blur');
    await page.mouse.up();
    await expectNaturalHelp(t, 'released outside after the blur');
    expect((await mainRange(t)).anchor).toBe(39);

    // SYNTHETIC: a release the page never saw (made in another window). The
    // next movement with no button down ends CodeMirror's mouse selection,
    // and the gesture with it. Playwright's own mouse is still down here, so
    // that movement is dispatched by hand.
    await focusPage();
    const unseen = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await blurPage();
    await page.waitForTimeout(200);
    await expectProtected(t, unseen.before, 'pressed, window unfocused, before the unseen release');
    await page.evaluate(({ x, y }) => document.dispatchEvent(new MouseEvent('mousemove', {
      clientX: x, clientY: y, buttons: 0, bubbles: true,
    })), outside);
    await expectNaturalHelp(t, 'movement with no button down');
    const ended = await mainRange(t);
    await page.waitForTimeout(200);
    // CodeMirror's selection ended too: it no longer follows the pointer.
    expect(await mainRange(t)).toEqual(ended);
    await page.mouse.up();

    // Focus back: a click and a fresh drag work, and help is ordinary.
    await focusPage();
    await clickSource(page, t, 'Last plain', 2);
    const caret = await mainRange(t);
    expect(caret.anchor).toBe(caret.head);
    const fresh = await f6f4Press(page, t, h);
    await page.mouse.move(fresh.to.x, fresh.to.y, { steps: 6 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after a fresh drag');
    await t.dialog.locator('.notes-cm-button[data-notes-help="table"]').hover();
    await expectHelp(h, 'table', '', 'toolbar hover after focus returns');
    await other.close();
    expect(t.log.posts).toHaveLength(0);
  });
});

// ── UX-WP01-F6-F5: the disclosure and a cancelled pointer respect the gesture ──
// Activates the Markdown help disclosure by keyboard, focusing it without
// scrolling, as the reviewer did mid-drag.
const toggleHelpByKey = async (page, h) => {
  await h.toggle.evaluate((button) => button.focus({ preventScroll: true }));
  await page.keyboard.press('Enter');
};
// Records every change to the help body's visibility from now on.
const watchHelpVisibility = (t) => t.dialog.locator('.notes-cm-help-body').evaluate((body) => {
  window.f6f5Visibility = [];
  window.f6f5Observer?.disconnect();
  window.f6f5Observer = new MutationObserver(() => window.f6f5Visibility.push(body.hidden));
  window.f6f5Observer.observe(body, { attributes: true, attributeFilter: ['hidden'] });
});
const helpVisibilityChanges = (page) => page.evaluate(() => window.f6f5Visibility.slice());
const disclosureState = (h) => h.toggle.evaluate((button) => ({
  expanded: button.getAttribute('aria-expanded'),
  hidden: button.closest('.notes-cm-help').querySelector('.notes-cm-help-body').hidden,
}));

test('UX-WP01-F6-F5: the help disclosure toggled mid-drag waits for the gesture, then takes its final state', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const box = await t.dialog.locator('#content-editor').boundingBox();

    // The reviewer's reproduction: pressed in the code block, the disclosure
    // collapsed by keyboard, back to the recorded end, released.
    const drag = await f6f4Press(page, t, h);
    await page.mouse.move(box.x - 24, (drag.from.y + drag.to.y) / 2, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'pressed outside');
    await watchHelpVisibility(t);
    await toggleHelpByKey(page, h);
    await frames(page, 4);
    // Nothing has happened yet: aria-expanded still tells what is shown.
    // Soft, so a failing run still reports the selection the drag made.
    expect.soft(await disclosureState(h), 'collapse requested mid-drag').toEqual({ expanded: 'true', hidden: false });
    await expectProtected(t, drag.before, 'collapse requested mid-drag');
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end');
    await page.mouse.up();
    const range = await mainRange(t);
    console.log(`F6-F5 disclosure collapse: intended ${drag.positions.from}-${drag.positions.to}, got ${JSON.stringify(range)}`);
    expect(range).toEqual({ anchor: 39, head: 57, ranges: 1 });
    // Then the collapse comes, once.
    await expect.poll(() => disclosureState(h), 'collapsed after the release').toEqual({ expanded: 'false', hidden: true });
    expect(await helpVisibilityChanges(page)).toEqual([true]);
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });

    // Expanding mid-drag, from collapsed, waits just the same.
    await page.mouse.move(0, 0);
    await clickSource(page, t, 'Last plain', 2);
    await page.mouse.move(0, 0);
    const from = await sourcePoint(t, 'const total', 2);
    const to = await sourcePoint(t, 'const more', 3);
    const positions = { from: await sourceAt(t, from), to: await sourceAt(t, to) };
    const frameTop = async () => (await gestureGeometry(t)).frameTop;
    const top = await frameTop();
    await page.mouse.move(from.x, from.y, { steps: 3 });
    await page.mouse.down();
    await page.mouse.move(box.x - 24, (from.y + to.y) / 2, { steps: 4 });
    await watchHelpVisibility(t);
    await toggleHelpByKey(page, h);
    await frames(page, 4);
    expect(await disclosureState(h), 'expand requested mid-drag').toEqual({ expanded: 'false', hidden: true });
    expect(await frameTop(), 'expand requested mid-drag').toBeCloseTo(top, 1);
    await page.mouse.move(to.x, to.y, { steps: 4 });
    await frames(page, 2);
    expect(await frameTop(), 'back at the end, collapsed').toBeCloseTo(top, 1);
    await page.mouse.up();
    console.log(`F6-F5 disclosure expand: intended ${positions.from}-${positions.to}, got ${JSON.stringify(await mainRange(t))}`);
    expect(await mainRange(t)).toEqual({ anchor: positions.from, head: positions.to, ranges: 1 });
    await expect.poll(() => disclosureState(h), 'expanded after the release').toEqual({ expanded: 'true', hidden: false });
    expect(await helpVisibilityChanges(page)).toEqual([false]);
    expect(positions).toEqual({ from: 39, to: 57 });

    // Repeated toggles resolve to the final one, with no state in between.
    // Two: back where it was, so nothing changes at all.
    const twice = await f6f4Press(page, t, h);
    await page.mouse.move(box.x - 24, (twice.from.y + twice.to.y) / 2, { steps: 4 });
    await watchHelpVisibility(t);
    await toggleHelpByKey(page, h);
    await page.keyboard.press('Enter');
    await frames(page, 4);
    expect(await disclosureState(h), 'toggled twice mid-drag').toEqual({ expanded: 'true', hidden: false });
    await expectProtected(t, twice.before, 'toggled twice mid-drag');
    await page.mouse.move(twice.to.x, twice.to.y, { steps: 4 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await frames(page, 4);
    expect(await disclosureState(h), 'toggled twice, released').toEqual({ expanded: 'true', hidden: false });
    expect(await helpVisibilityChanges(page)).toEqual([]);
    // Three: collapsed, applied once.
    const thrice = await f6f4Press(page, t, h);
    await page.mouse.move(box.x - 24, (thrice.from.y + thrice.to.y) / 2, { steps: 4 });
    await watchHelpVisibility(t);
    await toggleHelpByKey(page, h);
    await page.keyboard.press('Enter');
    await page.keyboard.press('Enter');
    await frames(page, 4);
    expect(await disclosureState(h), 'toggled three times mid-drag').toEqual({ expanded: 'true', hidden: false });
    await expectProtected(t, thrice.before, 'toggled three times mid-drag');
    await page.mouse.move(thrice.to.x, thrice.to.y, { steps: 4 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await expect.poll(() => disclosureState(h)).toEqual({ expanded: 'false', hidden: true });
    expect(await helpVisibilityChanges(page)).toEqual([true]);

    // With no gesture, the disclosure acts at once, by key and by click.
    await page.mouse.move(0, 0);
    await toggleHelpByKey(page, h);
    expect(await disclosureState(h), 'ordinary expand').toEqual({ expanded: 'true', hidden: false });
    await toggleHelpByKey(page, h);
    expect(await disclosureState(h), 'ordinary collapse').toEqual({ expanded: 'false', hidden: true });
    await h.toggle.click();
    await expect(h.body).toBeVisible();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');

    // A request settled by one gesture never carries into the next: a fresh
    // drag with no toggle leaves the disclosure as it is.
    await watchHelpVisibility(t);
    const fresh = await f6f4Press(page, t, h);
    await page.mouse.move(fresh.to.x, fresh.to.y, { steps: 6 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await frames(page, 4);
    expect(await disclosureState(h)).toEqual({ expanded: 'true', hidden: false });
    expect(await helpVisibilityChanges(page)).toEqual([]);
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after a fresh drag');

    // Destroyed with a collapse pending: nothing runs afterwards.
    const destroyed = await f6f4Press(page, t, h);
    await page.mouse.move(box.x - 24, (destroyed.from.y + destroyed.to.y) / 2, { steps: 4 });
    await toggleHelpByKey(page, h);
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.mouse.up();
    await page.waitForTimeout(300);
    await page.evaluate(() => window.f6f5Observer?.disconnect());
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F5: a cancelled pointer keeps the help held while CodeMirror goes on selecting, until the release', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const box = await t.dialog.locator('#content-editor').boundingBox();
    // SYNTHETIC: a pointercancel with no mouseup, as the reviewer dispatched
    // it. CodeMirror's mouse selection follows mouse events, so it goes on.
    const cancelPointer = (pointerType) => page.evaluate((type) => document.dispatchEvent(new PointerEvent('pointercancel', {
      isPrimary: true, pointerType: type, bubbles: true,
    })), pointerType);

    const drag = await f6f4Press(page, t, h);
    const outside = { x: box.x - 24, y: (drag.from.y + drag.to.y) / 2 };
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 4);
    const pressedOutside = await expectProtected(t, drag.before, 'outside while pressed');
    const headBefore = (await mainRange(t)).head;
    await cancelPointer('mouse');
    await page.waitForTimeout(400);
    const afterCancel = await expectProtected(t, drag.before, 'after the synthetic pointercancel');
    const range = await mainRange(t);
    console.log(`F6-F5 cancel: anchor ${range.anchor}, head ${headBefore} -> ${range.head}, scrollTop ${pressedOutside.scrollTop} -> ${afterCancel.scrollTop}, frame moved ${(afterCancel.frameTop - drag.before.frameTop).toFixed(2)}px`);
    expect(range.anchor).toBe(drag.positions.from);
    // Beside the source there is no autoscroll: the head stays put.
    if (afterCancel.scrollTop === pressedOutside.scrollTop) expect(range.head).toBe(headBefore);
    // CodeMirror goes on selecting: back at the recorded end, then released.
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end after the cancel');
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.waitForTimeout(300);
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    // Help sizing and interaction resume.
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released after the cancel, then left');
    await t.dialog.locator('.notes-cm-button[data-notes-help="table"]').hover();
    await expectHelp(h, 'table', '', 'toolbar hover after the cancel');
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'left the toolbar');

    // Cancelled, then released outside the source: the hold ends with it.
    const released = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await cancelPointer('mouse');
    await frames(page, 4);
    await expectProtected(t, released.before, 'cancelled outside');
    await page.mouse.up();
    await expectNaturalHelp(t, 'cancelled, released outside');
    expect((await mainRange(t)).anchor).toBe(39);

    // Cancelled, then typing: typing ends CodeMirror's selection and the gesture.
    const typed = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await cancelPointer('mouse');
    await frames(page, 4);
    await expectProtected(t, typed.before, 'cancelled, before typing');
    await page.keyboard.type('x');
    await expectNaturalHelp(t, 'typed after the cancel');
    const afterTyping = await mainRange(t);
    await page.waitForTimeout(200);
    expect(await mainRange(t)).toEqual(afterTyping);
    await page.mouse.up();
    await page.keyboard.press('Control+z');
    expect(await t.markdown()).toBe(F6F2_SHORT);

    // A touch press has no mouse selection, so its cancellation ends it: a
    // keyboard-focused toolbar control's topic waits until then.
    // SYNTHETIC: touch pointerdown and pointercancel, with no mouse movement.
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'before the touch press');
    await t.dialog.locator('#content-editor').evaluate((host) => {
      host.shadowRoot.querySelector('.cm-content').dispatchEvent(new PointerEvent('pointerdown', {
        isPrimary: true, pointerType: 'touch', bubbles: true, composed: true,
      }));
    });
    const shown = await shownHelp(h);
    await t.dialog.locator('.notes-cm-button[data-notes-help="table"]').evaluate((button) => button.focus());
    await frames(page, 4);
    expect(await shownHelp(h), 'touch pressed').toEqual(shown);
    await cancelPointer('touch');
    await expectHelp(h, 'table', '', 'touch cancelled');

    // Destroyed after a cancel, mid-gesture: nothing runs afterwards.
    await t.dialog.locator('.notes-cm-button[data-notes-help="table"]').evaluate((button) => button.blur());
    await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await cancelPointer('mouse');
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(0);
  });
});

// ── UX-WP01-F6-F6: the gesture belongs to the pointer that began it ──
// Records the pointer and mouse events the document sees from now on, with
// whether each was trusted, so a run shows what Chromium actually sent.
const watchGestureEvents = (page) => page.evaluate(() => {
  window.f6f6Events = [];
  if (window.f6f6Watching) return;
  window.f6f6Watching = true;
  for (const type of ['pointerdown', 'pointerup', 'pointercancel', 'mousedown', 'mouseup', 'mousemove']) {
    document.addEventListener(type, (event) => {
      if (type === 'mousemove' && event.buttons !== 0) return;
      window.f6f6Events.push({
        type, trusted: event.isTrusted, pointerType: event.pointerType, pointerId: event.pointerId,
        primary: event.isPrimary, buttons: event.buttons,
      });
    }, true);
  }
});
const gestureEvents = (page) => page.evaluate(() => window.f6f6Events.slice());

test('UX-WP01-F6-F6: an unrelated touch neither takes over nor ends a mouse selection gesture', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const box = await t.dialog.locator('#content-editor').boundingBox();
    const headerBox = await t.dialog.locator('.app-dialog-header').boundingBox();
    const header = { x: headerBox.x + 24, y: headerBox.y + headerBox.height / 2 };
    // EMULATED touch: Chromium's own touch input, through CDP. The mouse is
    // Playwright's real Chromium mouse (also CDP input), so both are trusted.
    const cdp = await page.context().newCDPSession(page);
    const touch = (type, point, id = 3) => cdp.send('Input.dispatchTouchEvent', {
      type, touchPoints: type === 'touchStart' || type === 'touchMove' ? [{ x: point.x, y: point.y, id }] : [],
    });

    // A. The reviewer's reproduction: pressed in the code block, out past the
    // source's left edge, an unrelated touch on the dialog header begins and
    // is cancelled, back to the recorded end, released.
    const drag = await f6f4Press(page, t, h);
    const outside = { x: box.x - 24, y: (drag.from.y + drag.to.y) / 2 };
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 4);
    const pressedOutside = await expectProtected(t, drag.before, 'outside while pressed');
    const headBefore = (await mainRange(t)).head;
    await watchGestureEvents(page);
    await touch('touchStart', header);
    await frames(page, 2);
    await touch('touchCancel');
    await page.waitForTimeout(400);
    const touchEvents = await gestureEvents(page);
    console.log(`F6-F6 touch events: ${JSON.stringify(touchEvents)}`);
    // The touch really was Chromium's: a trusted touch pointerdown and cancel.
    expect(touchEvents.filter((e) => e.pointerType === 'touch').map((e) => [e.type, e.trusted])).toEqual([
      ['pointerdown', true], ['pointercancel', true],
    ]);
    const afterCancel = await expectProtected(t, drag.before, 'after the unrelated touch was cancelled');
    const range = await mainRange(t);
    console.log(`F6-F6 cancel: anchor ${range.anchor}, head ${headBefore} -> ${range.head}, scrollTop ${pressedOutside.scrollTop} -> ${afterCancel.scrollTop}, frame moved ${(afterCancel.frameTop - drag.before.frameTop).toFixed(2)}px`);
    expect(range.anchor).toBe(drag.positions.from);
    expect(afterCancel.scrollTop).toBe(pressedOutside.scrollTop);
    expect(range.head, 'no help-driven selection movement').toBe(headBefore);
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end after the touch');
    await page.mouse.up();
    console.log(`F6-F6 mixed input: intended ${drag.positions.from}-${drag.positions.to}, got ${JSON.stringify(await mainRange(t))}`);
    expect(drag.positions).toEqual({ from: 39, to: 57 });
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.waitForTimeout(300);
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released after the unrelated touch, then left');

    // B. An unrelated touch released (not cancelled, and moved, so no tap)
    // ends nothing either: its trusted pointerup is not the mouse's. The
    // header is made touch-action: none for this step only, so the moved
    // touch is released rather than taken for a pan (which cancels it).
    const headerStyle = (value) => t.dialog.locator('.app-dialog-header').evaluate((el, v) => { el.style.touchAction = v; }, value);
    const released = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    await headerStyle('none');
    await watchGestureEvents(page);
    await touch('touchStart', header);
    await frames(page, 2);
    await touch('touchMove', { x: header.x + 60, y: header.y });
    await frames(page, 2);
    await touch('touchEnd');
    await page.waitForTimeout(400);
    const releaseEvents = await gestureEvents(page);
    console.log(`F6-F6 touch release events: ${JSON.stringify(releaseEvents)}`);
    expect(releaseEvents.filter((e) => e.pointerType === 'touch').map((e) => [e.type, e.trusted])).toEqual([
      ['pointerdown', true], ['pointerup', true],
    ]);
    // No compatibility mouse events: the moved touch was no tap.
    expect(releaseEvents.filter((e) => e.type.startsWith('mouse'))).toEqual([]);
    await headerStyle('');
    await expectProtected(t, released.before, 'after the unrelated touch was released');
    await page.mouse.move(released.to.x, released.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, released.before, 'back at the end after the touch release');
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released after the touch release, then left');

    // A tap, though, is followed by Chromium's trusted compatibility mouse
    // events (a no-button mousemove, mousedown, mouseup), and those end
    // CodeMirror's own mouse selection: the gesture ends with it, as at any
    // mouseup. Nothing help-driven moves the selection: its head stays where
    // the mouse last put it, and CodeMirror no longer follows the mouse.
    const tapped = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    const tappedHead = (await mainRange(t)).head;
    await watchGestureEvents(page);
    await touch('touchStart', header);
    await touch('touchEnd');
    await page.waitForTimeout(400);
    const tapEvents = await gestureEvents(page);
    console.log(`F6-F6 tap events: ${JSON.stringify(tapEvents)}`);
    expect(tapEvents.map((e) => [e.type, e.trusted])).toEqual(expect.arrayContaining([['mouseup', true]]));
    expect(await mainRange(t)).toEqual({ anchor: 39, head: tappedHead, ranges: 1 });
    await page.mouse.move(tapped.to.x, tapped.to.y, { steps: 4 });
    await frames(page, 2);
    expect(await mainRange(t), 'CodeMirror no longer follows the mouse').toEqual({ anchor: 39, head: tappedHead, ranges: 1 });
    await page.mouse.up();
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after the tap');

    // B. A touch pressed in the source itself, mid-gesture, does not become
    // the gesture's owner: its cancellation leaves the mouse's gesture held.
    const inside = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    const plain = await sourcePoint(t, 'Last plain', 2);
    await watchGestureEvents(page);
    await touch('touchStart', plain);
    await frames(page, 2);
    await touch('touchCancel');
    await page.waitForTimeout(400);
    const insideEvents = await gestureEvents(page);
    console.log(`F6-F6 in-source touch events: ${JSON.stringify(insideEvents)}`);
    expect(insideEvents.filter((e) => e.pointerType === 'touch').map((e) => [e.type, e.trusted])).toEqual([
      ['pointerdown', true], ['pointercancel', true],
    ]);
    await expectProtected(t, inside.before, 'after an in-source touch was cancelled');
    await page.mouse.move(inside.to.x, inside.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, inside.before, 'back at the end after the in-source touch');
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'released after the in-source touch, then left');

    // C. A touch on its own still ends at its cancellation (EMULATED): a
    // keyboard-focused toolbar control's topic waits until then.
    const table = t.dialog.locator('.notes-cm-button[data-notes-help="table"]');
    await expectNaturalHelp(t, 'before the lone touch');
    await touch('touchStart', plain);
    const shown = await shownHelp(h);
    await table.evaluate((button) => button.focus());
    await frames(page, 4);
    expect(await shownHelp(h), 'lone touch pressed').toEqual(shown);
    await touch('touchCancel');
    await expectHelp(h, 'table', '', 'lone touch cancelled');
    await table.evaluate((button) => button.blur());

    // C. Ownership is clean afterwards: ordinary mouse drags, and a release
    // the page never saw (SYNTHETIC no-button movement) still end gestures.
    const fresh = await f6f4Press(page, t, h);
    await page.mouse.move(fresh.to.x, fresh.to.y, { steps: 6 });
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after a fresh drag');
    const unseen = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, unseen.before, 'pressed before the unseen release');
    await page.evaluate(({ x, y }) => document.dispatchEvent(new MouseEvent('mousemove', {
      clientX: x, clientY: y, buttons: 0, bubbles: true,
    })), outside);
    await expectNaturalHelp(t, 'movement with no button down');
    await page.mouse.up();

    // C. Typing mid-gesture after an unrelated touch still ends the gesture.
    const typed = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await touch('touchStart', header);
    await touch('touchCancel');
    await frames(page, 4);
    await expectProtected(t, typed.before, 'touch cancelled, before typing');
    await page.keyboard.type('x');
    await expectNaturalHelp(t, 'typed after the unrelated touch');
    await page.mouse.up();
    await page.keyboard.press('Control+z');
    expect(await t.markdown()).toBe(F6F2_SHORT);

    // C. Destroyed mid-gesture after an unrelated touch: nothing runs afterwards.
    await page.mouse.move(0, 0);
    await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await touch('touchStart', header);
    await touch('touchCancel');
    await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.destroy());
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(t.log.posts).toHaveLength(0);
  });
});

test('UX-WP01-F6-F6: SYNTHETIC unrelated pointer events neither replace nor end the gesture owner; mouseup without pointerup ends it', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = f6f1Note(t, F6F2_SHORT);
    await page.setViewportSize({ width: 1280, height: 720 });
    const h = await f6f1Open(page, t, note, 'Bold here');
    const box = await t.dialog.locator('#content-editor').boundingBox();
    // SYNTHETIC: pointer events with chosen identities, dispatched by hand.
    const pointer = (type, init, inSource = false) => t.dialog.locator('#content-editor').evaluate((host, [kind, options, source]) => {
      const target = source ? host.shadowRoot.querySelector('.cm-content') : document;
      target.dispatchEvent(new PointerEvent(kind, { bubbles: true, composed: true, ...options }));
    }, [type, init, inSource]);

    // A second primary pointer of another type pressed in the source, then
    // released and cancelled, never replaces the mouse (pointerId 1).
    const drag = await f6f4Press(page, t, h);
    const outside = { x: box.x - 24, y: (drag.from.y + drag.to.y) / 2 };
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    await pointer('pointerdown', { pointerId: 9, pointerType: 'pen', isPrimary: true }, true);
    await pointer('pointerup', { pointerId: 9, pointerType: 'pen', isPrimary: true });
    await frames(page, 4);
    await expectProtected(t, drag.before, 'after a pen press and release');
    await pointer('pointerdown', { pointerId: 8, pointerType: 'touch', isPrimary: true }, true);
    await pointer('pointercancel', { pointerId: 8, pointerType: 'touch', isPrimary: true });
    await frames(page, 4);
    await expectProtected(t, drag.before, 'after a touch press and cancel');
    // A pointerup for the mouse's own id ends it, as the real release would.
    await page.mouse.move(drag.to.x, drag.to.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, drag.before, 'back at the recorded end');
    await page.mouse.up();
    expect(await mainRange(t)).toEqual({ anchor: 39, head: 57, ranges: 1 });
    await page.mouse.move(0, 0);
    await expectNaturalHelp(t, 'after the release');

    // A mouseup with no pointerup before it (CodeMirror's own ending) ends it.
    const lone = await f6f4Press(page, t, h);
    await page.mouse.move(outside.x, outside.y, { steps: 4 });
    await frames(page, 2);
    await expectProtected(t, lone.before, 'before a lone mouseup');
    await page.evaluate(({ x, y }) => document.dispatchEvent(new MouseEvent('mouseup', {
      clientX: x, clientY: y, button: 0, buttons: 0, bubbles: true,
    })), outside);
    await expectNaturalHelp(t, 'after a mouseup with no pointerup');
    await page.mouse.up();
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP01-F7: the drawn selection sits in CodeMirror's selection layer, under
// the content. A fenced line's raised background must not be painted by the
// line itself (which covered that layer, hiding selections in code); it is a
// pseudo-element stacked below the selection layer.
test('UX-WP01-F7: a selection inside a fenced code block is drawn above the code background', async ({ page }) => {
  await withProject(page, async (t) => {
    await t.visit();
    await t.open(t.alpha);
    const text = 'Before.\n\n```js\nconst answer = compute(2);\nreturn answer;\n```\n\nAfter.';
    await freshSource(page, t, text);
    const from = text.indexOf('answer');
    const to = text.indexOf('return answer') + 6;
    await page.evaluate(([anchor, head]) => {
      const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
      view.dispatch({ selection: { anchor, head } });
      view.focus();
    }, [from, to]);
    await frames(page, 2);
    const facts = await page.evaluate(() => {
      const root = document.querySelector('#content-editor').shadowRoot;
      const lines = [...root.querySelectorAll('.cm-notes-codeblock')];
      const layer = root.querySelector('.cm-selectionLayer');
      const scroller = root.querySelector('.cm-scroller');
      const z = (el, pseudo) => Number(getComputedStyle(el, pseudo).zIndex);
      // Every element from a code line up to the scroller must not form its own
      // stacking context, or the background would not share the layer's.
      const flat = lines.every((line) => {
        for (let el = line; el !== scroller; el = el.parentElement) {
          const s = getComputedStyle(el);
          if (s.zIndex !== 'auto' || s.transform !== 'none' || s.opacity !== '1' || s.isolation === 'isolate') return false;
        }
        return true;
      });
      const covered = [...root.querySelectorAll('.cm-selectionBackground')].map((el) => el.getBoundingClientRect());
      const selectedLines = lines.filter((line) => /answer/.test(line.textContent)).map((line) => line.getBoundingClientRect());
      return {
        codeLines: lines.length,
        lineBackgrounds: [...new Set(lines.map((line) => getComputedStyle(line).backgroundColor))],
        pseudoBackgrounds: [...new Set(lines.map((line) => getComputedStyle(line, '::before').backgroundColor))],
        pseudoBelowSelection: lines.every((line) => z(line, '::before') < z(layer)),
        flat,
        selectedLinesCovered: selectedLines.every((r) => covered.some((c) => c.top < r.bottom && c.bottom > r.top)),
        layerZ: z(layer),
        selection: root.querySelector('.cm-content').cmTile.root.view.state.selection.main.toJSON(),
      };
    });
    expect(facts.codeLines).toBe(4);
    // The lines themselves are transparent; the code background is underneath.
    expect(facts.lineBackgrounds).toEqual(['rgba(0, 0, 0, 0)']);
    expect(facts.pseudoBackgrounds).not.toContain('rgba(0, 0, 0, 0)');
    expect(facts.layerZ).toBeLessThan(0);
    expect(facts.pseudoBelowSelection).toBe(true);
    expect(facts.flat).toBe(true);
    expect(facts.selectedLinesCovered).toBe(true);
    expect(facts.selection).toEqual({ anchor: from, head: to });
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-A: existing inline formatting is recognised from the parse at the
// caret or within a selection; its active toolbar toggle (or shortcut) removes
// the whole span, and Bold, Italic, Strikethrough and Inline code show active,
// inactive or mixed (aria-pressed) as the caret and selection move.
const WP02A_SHOTS = fileURLToPath(new URL('../../test-results/notes-ux-wp02-a/', import.meta.url));
const WP02A_SOURCE = 'Plain **important text** and *soft* plus ~~gone~~ and `code` end.\n\n***both*** here';
// Replaces the whole source in one transaction (one Undo step).
const replaceSource = (page, text) => page.evaluate((value) => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value } });
}, text);
const selectSource = (page, ranges, main = 0) => page.evaluate(([list, index]) => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  // The bundle's own EditorSelection, as the selection's class.
  const EditorSelection = view.state.selection.constructor;
  view.dispatch({ selection: EditorSelection.create(list.map(([anchor, head]) => EditorSelection.range(anchor, head)), index) });
  view.focus();
}, [ranges, main]);
const selectionNow = (page) => page.evaluate(() => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  return { main: view.state.selection.mainIndex, ranges: view.state.selection.ranges.map(({ anchor, head }) => [anchor, head]) };
});
const pressedStates = (t) => t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => Object.fromEntries(buttons
  .filter((button) => ['Bold', 'Italic', 'Strikethrough', 'Inline code'].includes(button.getAttribute('aria-label')))
  .map((button) => [button.getAttribute('aria-label'), button.getAttribute('aria-pressed')])));
const expectPressed = (t, expected, message) => expect.poll(() => pressedStates(t), message).toEqual(expected);
const pressed = (bold, italic, strike, code) => ({ Bold: bold, Italic: italic, Strikethrough: strike, 'Inline code': code });
const at = (text, needle, offset = 0) => text.indexOf(needle) + offset;

test('UX-WP02-A: active inline toggles remove whole existing spans from a caret or partial selection, with active and mixed states', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02A_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Formatting Page', content: WP02A_SOURCE, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const off = pressed('false', 'false', 'false', 'false');

    // Ordinary text: every toggle inactive.
    await selectSource(page, [[2, 2]]);
    await expectPressed(t, off);

    // Caret inside Bold: Bold is active; the source and selection are untouched.
    const caret = at(WP02A_SOURCE, 'important', 5);
    await selectSource(page, [[caret, caret]]);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    expect(await t.markdown()).toBe(WP02A_SOURCE);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02A_SHOTS, 'active-bold-toolbar.png') });
    await t.dialog.screenshot({ path: path.join(WP02A_SHOTS, 'active-bold-dialog.png') });

    // Clicking the active Bold button removes the whole span; the caret keeps
    // its place in the text; the editor keeps focus; one Undo step.
    await t.tool('Bold').click();
    const unbolded = WP02A_SOURCE.replace('**important text**', 'important text');
    await expect.poll(t.markdown).toBe(unbolded);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret - 2, caret - 2]] });
    await expect(t.editor).toBeFocused();
    await expectPressed(t, off);
    // Undo and Redo restore the source, the caret and the toolbar's state.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(unbolded);
    await expectPressed(t, off);
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);

    // Ctrl+B does the same.
    await selectSource(page, [[caret, caret]]);
    await page.keyboard.press('Control+b');
    await expect.poll(t.markdown).toBe(unbolded);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);

    // A partial selection ("impor") removes the whole span and stays on the same text.
    const partial = at(WP02A_SOURCE, 'important');
    await selectSource(page, [[partial, partial + 5]]);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe(unbolded);
    await expect.poll(() => sourceSelection(t)).toBe('impor');
    await expectPressed(t, off);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02A_SHOTS, 'partial-selection-bold-removed.png') });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);
    await expect.poll(() => sourceSelection(t)).toBe('impor');

    // Italic, Strikethrough and Inline code alike, from a caret and from a partial selection.
    for (const [name, wrapped, plain, state] of [
      ['Italic', '*soft*', 'soft', pressed('false', 'true', 'false', 'false')],
      ['Strikethrough', '~~gone~~', 'gone', pressed('false', 'false', 'true', 'false')],
      ['Inline code', '`code`', 'code', pressed('false', 'false', 'false', 'true')],
    ]) {
      const inside = at(WP02A_SOURCE, wrapped) + wrapped.indexOf(plain) + 2;
      await selectSource(page, [[inside, inside]]);
      await expectPressed(t, state, name);
      await t.tool(name).click();
      await expect.poll(t.markdown, name).toBe(WP02A_SOURCE.replace(wrapped, plain));
      await expectPressed(t, off, name);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown, name).toBe(WP02A_SOURCE);
      // Backward partial selection: removed whole, still backward over the same text.
      await selectSource(page, [[inside + 1, inside - 1]]);
      await t.tool(name).click();
      await expect.poll(t.markdown, name).toBe(WP02A_SOURCE.replace(wrapped, plain));
      const { ranges } = await selectionNow(page);
      expect(ranges[0][0], name).toBeGreaterThan(ranges[0][1]);
      expect(await sourceSelection(t), name).toBe(plain.slice(1, 3));
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown, name).toBe(WP02A_SOURCE);
    }
    // Ctrl+E removes an existing code span from a caret too.
    const codeCaret = at(WP02A_SOURCE, '`code`', 3);
    await selectSource(page, [[codeCaret, codeCaret]]);
    await page.keyboard.press('Control+e');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE.replace('`code`', 'code'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);

    // The states follow the caret's arrow-key movement out of the span.
    const end = at(WP02A_SOURCE, 'text**', 4);
    await selectSource(page, [[end, end]]);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await page.keyboard.press('ArrowRight');
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await page.keyboard.press('ArrowRight');
    await expectPressed(t, off);
    await page.keyboard.press('ArrowLeft');
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));

    // Nested formatting: both Bold and Italic are active; each removes its own layer.
    const both = at(WP02A_SOURCE, 'both', 2);
    await selectSource(page, [[both, both]]);
    await expectPressed(t, pressed('true', 'true', 'false', 'false'));
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02A_SHOTS, 'active-bold-and-italic-toolbar.png') });
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe(WP02A_SOURCE.replace('***both***', '*both*'));
    await expectPressed(t, pressed('false', 'true', 'false', 'false'));
    expect(renderMarkdown(await t.markdown())).toContain('<p><em>both</em> here</p>');
    await page.keyboard.press('Control+z');
    await expectPressed(t, pressed('true', 'true', 'false', 'false'));
    await t.tool('Italic').click();
    await expect.poll(t.markdown).toBe(WP02A_SOURCE.replace('***both***', '**both**'));
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02A_SOURCE);

    // Mixed: a selection over plain and bold text; outlined, not filled.
    await selectSource(page, [[0, at(WP02A_SOURCE, 'important', 4)]]);
    await expectPressed(t, pressed('mixed', 'false', 'false', 'false'));
    const looks = await t.toolbar.evaluate((toolbar) => Object.fromEntries(['Bold', 'Italic'].map((name) => {
      const style = getComputedStyle(toolbar.querySelector(`[aria-label="${name}"]`));
      return [name, { border: style.borderTopStyle, color: style.borderTopColor, background: style.backgroundColor }];
    })));
    expect(looks.Bold.border).toBe('dashed');
    expect(looks.Italic.color).toBe('rgba(0, 0, 0, 0)');
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02A_SHOTS, 'mixed-bold-toolbar.png') });
    // And when selections disagree.
    await selectSource(page, [[caret, caret], [2, 2]]);
    await expectPressed(t, pressed('mixed', 'false', 'false', 'false'));
    // An active button looks different from a mixed one.
    await selectSource(page, [[caret, caret]]);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    const activeLook = await t.tool('Bold').evaluate((button) => {
      const style = getComputedStyle(button);
      return { border: style.borderTopStyle, background: style.backgroundColor };
    });
    expect(activeLook.border).toBe('solid');
    expect(activeLook.background).not.toBe(looks.Bold.background);

    // Several selections: two carets in one span and one in another remove each
    // span once, as one Undo step, keeping every selection and the primary.
    const multi = 'one **alpha beta** two **gamma** three';
    await replaceSource(page, multi);
    const a1 = at(multi, 'alpha', 2);
    const a2 = at(multi, 'beta', 2);
    const g = at(multi, 'gamma', 2);
    await selectSource(page, [[a1, a1], [a2, a2], [g, g]], 2);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await t.tool('Bold').click();
    await expect.poll(t.markdown).toBe('one alpha beta two gamma three');
    expect(await selectionNow(page)).toEqual({ main: 2, ranges: [[a1 - 2, a1 - 2], [a2 - 2, a2 - 2], [g - 6, g - 6]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(multi);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe('one alpha beta two gamma three');

    // A removal that would change how the Markdown reads is declined untouched,
    // with the status line saying so; nothing is recorded.
    await replaceSource(page, '**a*b**c*');
    await selectSource(page, [[5, 5]]);
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));
    await t.tool('Bold').click();
    await expect(t.dialog.locator('.notes-cm-status')).toHaveText('This formatting could not be changed safely here; edit its Markdown directly.');
    expect(await t.markdown()).toBe('**a*b**c*');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('one alpha beta two gamma three');

    // UX-WP01 stays: the styled tooltip and the caret's contextual help.
    await page.mouse.move(0, 0);
    await t.tool('Bold').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('1');
    expect((await tooltipFacts(t.tool('Bold'))).content).toContain('Bold (Ctrl+B)');
    await page.mouse.move(0, 0);
    const h = help(t);
    await h.expand();
    await replaceSource(page, 'x **bold** y');
    await selectSource(page, [[5, 5]]);
    await page.mouse.move(0, 0);
    await expectHelp(h, 'bold');
    await expectPressed(t, pressed('true', 'false', 'false', 'false'));

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-B: existing headings, lists, tasks and quotations are recognised from
// the parse wherever the caret or selection is. The Heading menu marks the
// current level (or Paragraph), with no single level marked when the selected
// lines disagree; Quote and the list toggles show active, inactive or mixed
// (aria-pressed); each command changes or removes the existing formatting
// whole, as one Undo step, and a declined one says so and changes nothing.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP02B_SHOTS = process.env.NOTES_WP02B_SHOTS
  ? path.resolve(process.env.NOTES_WP02B_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-b/', import.meta.url));
const WP02B_SOURCE = '## Chapter overview ##\n\nIntro paragraph.\n\n- first bullet\n- second bullet\n\n1. one\n2. two\n\n> quoted line';
const WP02B_TASKS = '- [x] Prepare assets\n- [ ] Review captions\nPublish release';
const blockPressedStates = (t) => t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => Object.fromEntries(buttons
  .filter((button) => ['Quote', 'Bullet list', 'Numbered list', 'Task list'].includes(button.getAttribute('aria-label')))
  .map((button) => [button.getAttribute('aria-label'), button.getAttribute('aria-pressed')])));
const blocksPressed = (quote, bullet, ordered, task) => ({ Quote: quote, 'Bullet list': bullet, 'Numbered list': ordered, 'Task list': task });
const expectBlocks = (t, expected, message) => expect.poll(() => blockPressedStates(t), message).toEqual(expected);
// Each Heading menu item: its label, whether it is current, whether it is mixed.
const headingMarks = (t) => t.dialog.locator('.notes-cm-popup--menu[aria-label="Heading"] .notes-cm-menu-item').evaluateAll((entries) => entries
  .map((entry) => [entry.firstChild.textContent, entry.getAttribute('aria-current'), entry.dataset.notesState ?? null]));
const marked = (current, mixed = []) => ['Heading 1', 'Heading 2', 'Heading 3', 'Heading 4', 'Heading 5', 'Heading 6', 'Paragraph']
  .map((label) => [label, label === current ? 'true' : null, mixed.includes(label) ? 'mixed' : null]);
const expectHeadingMarks = (t, current, mixed, message) => expect.poll(() => headingMarks(t), message).toEqual(marked(current, mixed));
const DECLINED_STATUS = 'This formatting could not be changed safely here; edit its Markdown directly.';

test('UX-WP02-B: the Heading menu marks the current level, block toggles show their state, and existing headings, lists, tasks and quotes change whole', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02B_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Blocks Page', content: WP02B_SOURCE, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    const item = (name) => headingMenu.getByRole('menuitem', { name, exact: true });
    const status = t.dialog.locator('.notes-cm-status');
    const off = blocksPressed('false', 'false', 'false', 'false');
    const level3 = WP02B_SOURCE.replace('## Chapter', '### Chapter');

    // A caret in the heading's text: the menu marks Heading 2 as current, and
    // opening it keeps the source's selection.
    const caret = at(WP02B_SOURCE, 'overview', 3);
    await selectSource(page, [[caret, caret]]);
    await expectBlocks(t, off);
    await expectHeadingMarks(t, 'Heading 2');
    await t.tool('Heading').click();
    await expect(headingMenu).toBeVisible();
    await expect(item('Heading 1')).toBeFocused();
    await expect(item('Heading 2')).toHaveAttribute('aria-current', 'true');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_SHOTS, 'heading-menu-current-level.png') });
    // Heading 3 changes the level; the closing marks stay; the caret keeps its text.
    await item('Heading 3').click();
    await expect.poll(t.markdown).toBe(level3);
    await expect(t.editor).toBeFocused();
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret + 1, caret + 1]] });
    await expectHeadingMarks(t, 'Heading 3');
    // Choosing the current level again makes it text: closing marks go too.
    await t.tool('Heading').click();
    await item('Heading 3').click();
    const plainHeading = WP02B_SOURCE.replace('## Chapter overview ##', 'Chapter overview');
    await expect.poll(t.markdown).toBe(plainHeading);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret - 3, caret - 3]] });
    await expectHeadingMarks(t, 'Paragraph');
    // Undo and Redo restore the source and the menu's marks, one step each.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(level3);
    await expectHeadingMarks(t, 'Heading 3');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);
    await expectHeadingMarks(t, 'Heading 2');
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(level3);
    await expectHeadingMarks(t, 'Heading 3');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);

    // Paragraph: marked current in ordinary text, where it changes nothing;
    // on the heading it takes the opening and closing marks off.
    const intro = at(WP02B_SOURCE, 'paragraph', 2);
    await selectSource(page, [[intro, intro]]);
    await expectHeadingMarks(t, 'Paragraph');
    await t.tool('Heading').click();
    await expect(item('Paragraph')).toHaveAttribute('aria-current', 'true');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_SHOTS, 'heading-menu-paragraph-option.png') });
    await item('Paragraph').click();
    expect(await t.markdown()).toBe(WP02B_SOURCE);
    await expect(status).toHaveText('');
    // No history entry: the Redo step from before is still there.
    await expect(t.tool('Redo')).toBeEnabled();
    await selectSource(page, [[caret, caret]]);
    await t.tool('Heading').click();
    await item('Paragraph').click();
    await expect.poll(t.markdown).toBe(plainHeading);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);

    // Mixed heading lines: no level is current; each level present is marked mixed.
    await selectSource(page, [[0, intro]]);
    await expectHeadingMarks(t, null, ['Heading 2', 'Paragraph']);
    await t.tool('Heading').click();
    await expect(headingMenu.locator('[aria-current]')).toHaveCount(0);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_SHOTS, 'heading-menu-mixed-lines.png') });
    await page.keyboard.press('Escape');
    await expect(headingMenu).toBeHidden();

    // A bulleted item, from a caret in its text: Bullet list is active.
    const first = at(WP02B_SOURCE, 'first', 2);
    await selectSource(page, [[first, first]]);
    await expectBlocks(t, blocksPressed('false', 'true', 'false', 'false'));
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02B_SHOTS, 'active-bullet-list-toolbar.png') });
    await t.tool('Bullet list').click();
    await expect.poll(t.markdown).toBe(WP02B_SOURCE.replace('- first bullet', 'first bullet'));
    await expectBlocks(t, off);
    await expect(t.editor).toBeFocused();
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[first - 2, first - 2]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);
    await expectBlocks(t, blocksPressed('false', 'true', 'false', 'false'));
    // The second item alone would join the first: declined, said, nothing recorded.
    const second = at(WP02B_SOURCE, 'second', 2);
    await selectSource(page, [[second, second]]);
    await t.tool('Bullet list').click();
    await expect(status).toHaveText(DECLINED_STATUS);
    expect(await t.markdown()).toBe(WP02B_SOURCE);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[second, second]] });

    // Mixed: the intro paragraph and both items, outlined, not filled; and
    // two carets that disagree.
    await selectSource(page, [[intro, second]]);
    await expectBlocks(t, blocksPressed('false', 'mixed', 'false', 'false'));
    const looks = await t.toolbar.evaluate((toolbar) => Object.fromEntries(['Bullet list', 'Quote'].map((name) => {
      const style = getComputedStyle(toolbar.querySelector(`[aria-label="${name}"]`));
      return [name, { border: style.borderTopStyle, color: style.borderTopColor }];
    })));
    expect(looks['Bullet list'].border).toBe('dashed');
    expect(looks.Quote.color).toBe('rgba(0, 0, 0, 0)');
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02B_SHOTS, 'mixed-bullet-list-toolbar.png') });
    await selectSource(page, [[first, first], [intro, intro]], 1);
    await expectBlocks(t, blocksPressed('false', 'mixed', 'false', 'false'));
    // Applied to a mixed selection: the paragraph becomes an item, the items keep theirs.
    await selectSource(page, [[second, intro]]);
    await t.tool('Bullet list').click();
    await expect.poll(t.markdown).toBe(WP02B_SOURCE.replace('Intro paragraph.', '- Intro paragraph.'));
    await expectBlocks(t, blocksPressed('false', 'true', 'false', 'false'));
    // Still backward over the same text.
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[second + 2, intro + 2]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);

    // A numbered list: active from a caret; the whole list comes off, and back.
    const two = at(WP02B_SOURCE, 'two', 1);
    await selectSource(page, [[two, two]]);
    await expectBlocks(t, blocksPressed('false', 'false', 'true', 'false'));
    await selectSource(page, [[at(WP02B_SOURCE, 'one', 1), two]]);
    await t.tool('Numbered list').click();
    await expect.poll(t.markdown).toBe(WP02B_SOURCE.replace('1. one\n2. two', 'one\ntwo'));
    await expectBlocks(t, off);
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);
    await expectBlocks(t, blocksPressed('false', 'false', 'true', 'false'));

    // A quotation: active from a caret; removed without selecting its marker.
    const quoted = at(WP02B_SOURCE, 'quoted', 3);
    await selectSource(page, [[quoted, quoted]]);
    await expectBlocks(t, blocksPressed('true', 'false', 'false', 'false'));
    await t.tool('Quote').click();
    await expect.poll(t.markdown).toBe(WP02B_SOURCE.replace('> quoted line', 'quoted line'));
    await expectBlocks(t, off);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_SOURCE);
    await expectBlocks(t, blocksPressed('true', 'false', 'false', 'false'));

    // Tasks: ordinary lines join; existing tasks keep their state; then, every
    // line a task, the whole prefix comes off.
    await replaceSource(page, WP02B_TASKS);
    await selectSource(page, [[0, WP02B_TASKS.length]]);
    await expectBlocks(t, blocksPressed('false', 'false', 'false', 'mixed'));
    await t.tool('Task list').click();
    const tasks = '- [x] Prepare assets\n- [ ] Review captions\n- [ ] Publish release';
    await expect.poll(t.markdown).toBe(tasks);
    await expectBlocks(t, blocksPressed('false', 'false', 'false', 'true'));
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_SHOTS, 'task-list-state-preserved.png') });
    await t.tool('Task list').click();
    await expect.poll(t.markdown).toBe('Prepare assets\nReview captions\nPublish release');
    await expectBlocks(t, off);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(tasks);
    await expectBlocks(t, blocksPressed('false', 'false', 'false', 'true'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02B_TASKS);
    await expectBlocks(t, blocksPressed('false', 'false', 'false', 'mixed'));
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(tasks);

    // A Setext heading reads as its level, and the menu's change is declined.
    await replaceSource(page, 'Title\n=====');
    await selectSource(page, [[2, 2]]);
    await expectHeadingMarks(t, 'Heading 1');
    await t.tool('Heading').click();
    await item('Heading 2').click();
    await expect(status).toHaveText(DECLINED_STATUS);
    expect(await t.markdown()).toBe('Title\n=====');

    // UX-WP01 stays: styled tooltips, and the updated help for these controls.
    await page.mouse.move(0, 0);
    await t.tool('Task list').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Task list'))).opacity).toBe('1');
    expect((await tooltipFacts(t.tool('Task list'))).content).toContain('Task list');
    await page.mouse.move(0, 0);
    const h = help(t);
    await h.expand();
    for (const [name, topic, text] of [
      ['Heading', 'heading', 'choose another level to change it, or its own level or Paragraph to make it text again'],
      ['Quote', 'quote', 'remove its > without selecting it'],
      ['Bullet list', 'bullet', 'remove its bullet'],
      ['Numbered list', 'ordered', 'remove its number'],
      ['Task list', 'task', 'existing tasks stay open or completed. When every selected line is a task, the task markers are removed'],
    ]) {
      await t.tool(name).hover();
      await expect.poll(async () => (await shownHelp(h)).topic, name).toBe(topic);
      await expect(h.current.locator('.notes-cm-help-description'), name).toContainText(text);
    }
    await page.mouse.move(0, 0);

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-B-F1: the block commands decline what would change code, the text's
// inline meaning or an unselected line's block, saying so and recording
// nothing; Heading 5 and 6 are shown in the Heading menu as read-only context.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP02B_F1_SHOTS = process.env.NOTES_WP02B_F1_SHOTS
  ? path.resolve(process.env.NOTES_WP02B_F1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-b-f1/', import.meta.url));
const headingNoteOf = (t) => t.dialog.locator('.notes-cm-popup--menu[aria-label="Heading"] .notes-cm-menu-note');

test('UX-WP02-B-F1: protected blank lines, inline meaning and unselected lines are kept; Heading 5 and 6 are menu levels', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02B_F1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Corrections Page', content: 'Start', projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    const item = (name) => headingMenu.getByRole('menuitem', { name, exact: true });
    const status = t.dialog.locator('.notes-cm-status');
    const commands = [
      ['Heading 2', async () => { await t.tool('Heading').click(); await item('Heading 2').click(); }],
      ['Quote', () => t.tool('Quote').click()],
      ['Bullet list', () => t.tool('Bullet list').click()],
      ['Numbered list', () => t.tool('Numbered list').click()],
      ['Task list', () => t.tool('Task list').click()],
    ];
    // Each command is declined: status said, source and selection kept, and
    // nothing recorded (one Undo still takes back the source replacement).
    const expectAllDeclined = async (source, ranges, names = commands.map(([name]) => name)) => {
      await replaceSource(page, source);
      for (const [name, run] of commands.filter(([each]) => names.includes(each))) {
        await selectSource(page, ranges);
        await run();
        await expect(status, name).toHaveText(DECLINED_STATUS);
        expect(await t.markdown(), name).toBe(source);
        expect(await selectionNow(page), name).toEqual({ main: 0, ranges });
      }
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).not.toBe(source);
    };

    // F1: the empty line inside fenced code, indented code and an HTML block.
    const fenced = 'alpha\n\n```\ncode\n\nmore\n```\n\nomega';
    const inFence = at(fenced, 'code\n', 5);
    await expectAllDeclined(fenced, [[inFence, inFence]]);
    await replaceSource(page, fenced);
    await selectSource(page, [[inFence, inFence]]);
    await t.tool('Bullet list').click();
    await expect(status).toHaveText(DECLINED_STATUS);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F1_SHOTS, 'protected-blank-line-declined.png') });
    await expectAllDeclined('    a\n\n    b', [[6, 6]]);
    await expectAllDeclined('<pre>\na\n\nb\n</pre>', [[8, 8]]);
    // An ordinary blank line is still formatted.
    const ordinary = 'alpha\n\n\nomega';
    await replaceSource(page, ordinary);
    await selectSource(page, [[7, 7]]);
    await t.tool('Heading').click();
    await item('Heading 2').click();
    await expect.poll(t.markdown).toBe('alpha\n\n## \nomega');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[10, 10]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(ordinary);

    // F2: literal trailing hashes, and emphasis across two lines.
    await expectAllDeclined('Release notes ###', [[2, 2]], ['Heading 2']);
    const emphasis = '*first\nsecond*';
    await expectAllDeclined(emphasis, [[0, emphasis.length]], ['Heading 2', 'Bullet list', 'Numbered list', 'Task list']);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F1_SHOTS, 'inline-meaning-declined.png') });
    // An ordinary heading keeps its inline formatting.
    const plain = 'Some *soft* text';
    await replaceSource(page, plain);
    await selectSource(page, [[2, 2]]);
    await t.tool('Heading').click();
    await item('Heading 2').click();
    await expect.poll(t.markdown).toBe(`## ${plain}`);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(plain);

    // F3: the unselected second line would continue the new item or quote.
    const lazy = 'First line\nsecond line';
    const caret = 'First '.length;
    await expectAllDeclined(lazy, [[caret, caret]], ['Quote', 'Bullet list', 'Numbered list', 'Task list']);
    // Both lines selected: each becomes its own item, as one Undo step.
    await replaceSource(page, lazy);
    await selectSource(page, [[0, lazy.length]]);
    await t.tool('Bullet list').click();
    await expect.poll(t.markdown).toBe('- First line\n- second line');
    await expectBlocks(t, blocksPressed('false', 'true', 'false', 'false'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(lazy);
    // A lazy continuation line is shown in the list it continues: mixed.
    const continued = '- First line\nsecond line';
    await replaceSource(page, continued);
    const lazyCaret = at(continued, 'second', 2);
    await selectSource(page, [[lazyCaret, lazyCaret]]);
    await expectBlocks(t, blocksPressed('false', 'mixed', 'false', 'false'));
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP02B_F1_SHOTS, 'lazy-continuation-mixed-toolbar.png') });

    // F4, superseded by WP03B-1: Heading 5 and 6 are the menu's own items,
    // marked current as the other levels are, with no read-only note.
    for (const level of [5, 6]) {
      const source = `${'#'.repeat(level)} Title`;
      await replaceSource(page, source);
      await selectSource(page, [[source.length - 2, source.length - 2]]);
      await expect(t.tool('Heading')).not.toHaveAccessibleDescription(/Current heading|Some selected lines/);
      await expectHeadingMarks(t, `Heading ${level}`);
      await t.tool('Heading').click();
      await expect(headingMenu).toBeVisible();
      await expect(headingNoteOf(t)).toHaveCount(0);
      await expect(headingMenu.getByRole('menuitem')).toHaveText(['Heading 1#', 'Heading 2##', 'Heading 3###', 'Heading 4####', 'Heading 5#####', 'Heading 6######', 'Paragraphtext']);
      await expect(headingMenu.locator('[aria-current]')).toHaveCount(1);
      await expect(item(`Heading ${level}`)).toHaveAttribute('aria-current', 'true');
      await expect(item('Heading 1')).toBeFocused();
      await page.keyboard.press('ArrowUp');
      await expect(item('Paragraph')).toBeFocused();
      await page.keyboard.press('ArrowDown');
      await expect(item('Heading 1')).toBeFocused();
      await page.mouse.move(0, 0);
      await t.dialog.screenshot({ path: path.join(WP02B_F1_SHOTS, `heading-menu-heading-${level}-context.png`) });
      await page.keyboard.press('Escape');
      await expect(headingMenu).toBeHidden();
      await expect(t.tool('Heading')).toBeFocused();
    }
    // Mixed: each level some lines have is marked mixed, 5 included.
    const mixed = '##### Five\n## Two';
    await replaceSource(page, mixed);
    await selectSource(page, [[0, mixed.length]]);
    await expectHeadingMarks(t, null, ['Heading 2', 'Heading 5']);
    await t.tool('Heading').click();
    await expect(headingNoteOf(t)).toHaveCount(0);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F1_SHOTS, 'heading-menu-mixed-heading-5.png') });
    await page.keyboard.press('Escape');
    // Levels 1–4 and Paragraph: marked as before.
    await replaceSource(page, '## Two');
    await selectSource(page, [[4, 4]]);
    await expectHeadingMarks(t, 'Heading 2');
    await expect(t.tool('Heading')).not.toHaveAccessibleDescription(/Current heading|Some selected lines/);
    await t.tool('Heading').click();
    await expect(headingNoteOf(t)).toHaveCount(0);
    await item('Heading 3').click();
    await expect.poll(t.markdown).toBe('### Two');

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-B-F2: every selection is checked, a protected blank line among them
// too; hard breaks and code indentation keep their meaning; untouched quotes
// and lists are never joined or divided. The Heading trigger's computed
// description gives its context and its help; the menu with a long context
// note fits a narrow screen.
const WP02B_F2_SHOTS = process.env.NOTES_WP02B_F2_SHOTS
  ? path.resolve(process.env.NOTES_WP02B_F2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-b-f2/', import.meta.url));
const HEADING_HELP = 'Make the current lines a section heading (levels 1–6).';
// The Heading trigger's description as Chromium's accessibility tree computes it.
async function headingTriggerDescription(page) {
  const cdp = await page.context().newCDPSession(page);
  try {
    const { nodes } = await cdp.send('Accessibility.getFullAXTree');
    return nodes
      .filter((node) => !node.ignored && node.name?.value === 'Heading' && /button/i.test(node.role?.value ?? ''))
      .map((node) => node.description?.value ?? '');
  } finally {
    await cdp.detach();
  }
}

test('UX-WP02-B-F2: complete selections, meaningful whitespace and container ownership are kept; the Heading context is described and fits narrow screens', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02B_F2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Validation Page', content: 'Start', projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    const item = (name) => headingMenu.getByRole('menuitem', { name, exact: true });
    const status = t.dialog.locator('.notes-cm-status');
    const commands = [
      ['Heading 2', async () => { await t.tool('Heading').click(); await item('Heading 2').click(); }],
      ['Quote', () => t.tool('Quote').click()],
      ['Bullet list', () => t.tool('Bullet list').click()],
      ['Numbered list', () => t.tool('Numbered list').click()],
      ['Task list', () => t.tool('Task list').click()],
    ];
    // Each command is declined: status said, source, selections and primary
    // kept, nothing recorded (one Undo takes back the source replacement).
    const expectAllDeclined = async (source, ranges, main = 0, names = commands.map(([name]) => name)) => {
      await replaceSource(page, source);
      for (const [name, run] of commands.filter(([each]) => names.includes(each))) {
        await selectSource(page, ranges, main);
        await run();
        await expect(status, name).toHaveText(DECLINED_STATUS);
        expect(await t.markdown(), name).toBe(source);
        expect(await selectionNow(page), name).toEqual({ main, ranges });
      }
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).not.toBe(source);
    };
    const expectApplied = async (source, ranges, run, result) => {
      await replaceSource(page, source);
      await selectSource(page, ranges);
      await run();
      await expect.poll(t.markdown).toBe(result);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(source);
      expect(await selectionNow(page)).toEqual({ main: 0, ranges });
    };

    // A: a caret in Intro with the primary caret on the fence's blank line.
    const fenced = 'Intro\n\n```text\nalpha\n\nomega\n```';
    await expectAllDeclined(fenced, [[2, 2], [21, 21]], 1);
    await expectAllDeclined(fenced, [[2, 2], [21, 21]], 0);
    await expectAllDeclined('Intro\n\n    a\n\n    b', [[2, 2], [14, 14]], 1);
    await expectAllDeclined('Intro\n\n<pre>\na\n\nb\n</pre>', [[2, 2], [15, 15]], 0);
    await replaceSource(page, fenced);
    await selectSource(page, [[2, 2], [21, 21]], 1);
    await t.tool('Quote').click();
    await expect(status).toHaveText(DECLINED_STATUS);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F2_SHOTS, 'protected-multi-selection-declined.png') });
    // An ordinary blank line in another selection is still set aside.
    await expectApplied('Intro\n\n\nomega', [[2, 2], [7, 7]], async () => {
      await t.tool('Heading').click();
      await item('Heading 2').click();
    }, '## Intro\n\n\nomega');

    // B: a hard break, a quoted fence's indentation, a quoted tab-indented line.
    await expectAllDeclined('alpha  \nomega', [[2, 2]], 0, ['Heading 2', 'Bullet list', 'Numbered list', 'Task list']);
    await expectAllDeclined('alpha\\\nomega', [[2, 2]], 0, ['Heading 2']);
    await expectAllDeclined('>  ```\n>one\n>\ttwo\n>  ```', [[0, 24]], 0, ['Quote']);
    await expectAllDeclined('>\t\t`code`\n> more', [[0, 16]], 0, ['Quote']);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F2_SHOTS, 'meaningful-whitespace-declined.png') });
    await expectApplied('alpha  \nomega', [[0, 13]], () => t.tool('Quote').click(), '> alpha  \n> omega');
    await expectApplied('```js\nconst a\n\tb\n```', [[0, 20]], () => t.tool('Quote').click(), '> ```js\n> const a\n> \tb\n> ```');

    // C: untouched quotations and lists are never joined or divided.
    await expectAllDeclined('> first\n## Bridge\n> last', [[13, 13]], 0, ['Quote']);
    await expectAllDeclined('> first\n> ## Bridge\n> last', [[15, 15]], 0, ['Quote']);
    await expectAllDeclined('- first\n\nintro\n\n- last', [[11, 11]], 0, ['Bullet list', 'Task list']);
    await expectAllDeclined('- first\n\n- mid\n\n- last', [[12, 12]], 0, ['Bullet list', 'Numbered list']);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02B_F2_SHOTS, 'container-ownership-declined.png') });
    // Ordinary changes still apply as one Undo step.
    await expectApplied('First\n\nSecond', [[2, 2]], () => t.tool('Quote').click(), '> First\n\nSecond');
    await expectApplied('- a\n- b\nc', [[8, 8]], () => t.tool('Bullet list').click(), '- a\n- b\n- c');
    await expectApplied('- a\n- b\n- c', [[6, 6]], () => t.tool('Task list').click(), '- a\n- [ ] b\n- c');
    await expectApplied('- a\n- b', [[0, 7]], () => t.tool('Numbered list').click(), '1. a\n2. b');
    await expectApplied('Title', [[2, 2]], async () => {
      await t.tool('Heading').click();
      await item('Heading 2').click();
    }, '## Title');

    // D, superseded by WP03B-1: with every level a menu item, the trigger's
    // computed description is its help alone, wherever the caret is; the
    // menu marks the level instead.
    const describes = (context) => expect.poll(() => headingTriggerDescription(page))
      .toEqual([context ? `${context} ${HEADING_HELP}` : HEADING_HELP].map((start) => expect.stringMatching(`^${start.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`)));
    for (const level of [5, 6]) {
      const source = `${'#'.repeat(level)} Title`;
      await replaceSource(page, source);
      await selectSource(page, [[source.length - 2, source.length - 2]]);
      await describes(null);
      await expectHeadingMarks(t, `Heading ${level}`);
      await expect(t.tool('Heading')).toHaveAccessibleName('Heading');
      await expect(t.tool('Heading')).toHaveAccessibleDescription(/^Make the current lines a section heading \(levels 1–6\)/);
    }
    const mixed = '##### Five\n## Two\n###### Six';
    await replaceSource(page, mixed);
    await selectSource(page, [[0, mixed.length]]);
    await describes(null);
    await expectHeadingMarks(t, null, ['Heading 2', 'Heading 5', 'Heading 6']);
    await expect(t.tool('Heading')).toHaveAccessibleName('Heading');
    await replaceSource(page, '## Two');
    await selectSource(page, [[4, 4]]);
    await describes(null);
    await replaceSource(page, 'Plain');
    await selectSource(page, [[2, 2]]);
    await describes(null);
    // Moving the caret, and typing, change the marked level.
    const moving = '##### Five\nPlain';
    await replaceSource(page, moving);
    await selectSource(page, [[8, 8]]);
    await expectHeadingMarks(t, 'Heading 5');
    await page.keyboard.press('ArrowDown');
    await expectHeadingMarks(t, 'Paragraph');
    await page.keyboard.press('Home');
    await page.keyboard.type('###### ');
    await expect.poll(t.markdown).toBe('##### Five\n###### Plain');
    await expectHeadingMarks(t, 'Heading 6');
    await describes(null);
    await expect(t.editor).toBeFocused();

    // E: the mixed menu fits the screen at 320px, 390px and on the desktop:
    // its seven levels are all readable, the toolbar stays put (WP03B-1: no
    // note any more).
    const toolbarBoxes = () => t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => buttons.map((button) => {
      const box = button.getBoundingClientRect();
      return [box.x, box.y, box.width, box.height].map(Math.round);
    }));
    const menuGeometry = () => headingMenu.evaluate((menu) => {
      const box = menu.getBoundingClientRect();
      return {
        left: box.left,
        right: box.right,
        viewport: document.documentElement.clientWidth,
        notes: menu.querySelectorAll('.notes-cm-menu-note').length,
        itemsClipped: [...menu.querySelectorAll('.notes-cm-menu-item')]
          .filter((entry) => entry.scrollWidth > entry.clientWidth + 1 || entry.getBoundingClientRect().right > box.right + 0.5).length,
      };
    });
    for (const [name, viewport] of [['320', { width: 320, height: 640 }], ['390', { width: 390, height: 640 }], ['desktop', { width: 1280, height: 800 }]]) {
      await page.setViewportSize(viewport);
      await replaceSource(page, mixed);
      await selectSource(page, [[0, mixed.length]]);
      await describes(null);
      const before = await toolbarBoxes();
      await t.tool('Heading').click();
      await expect(headingMenu).toBeVisible();
      await expectHeadingMarks(t, null, ['Heading 2', 'Heading 5', 'Heading 6']);
      const geometry = await menuGeometry();
      expect(geometry.left, name).toBeGreaterThanOrEqual(0);
      expect(geometry.right, name).toBeLessThanOrEqual(geometry.viewport);
      expect(geometry, name).toMatchObject({ notes: 0, itemsClipped: 0 });
      expect(await toolbarBoxes(), name).toEqual(before);
      await expect(headingMenu.getByRole('menuitem')).toHaveText(['Heading 1#', 'Heading 2##', 'Heading 3###', 'Heading 4####', 'Heading 5#####', 'Heading 6######', 'Paragraphtext']);
      await expect(item('Heading 1')).toBeFocused();
      await page.keyboard.press('ArrowUp');
      await expect(item('Paragraph')).toBeFocused();
      await page.keyboard.press('ArrowDown');
      await expect(item('Heading 1')).toBeFocused();
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP02B_F2_SHOTS, `heading-menu-mixed-${name}.png`) });
      await page.keyboard.press('Escape');
      await expect(headingMenu).toBeHidden();
      await expect(t.tool('Heading')).toBeFocused();
    }
    // The ordinary Heading 2 menu at 320px still fits, with no note.
    await page.setViewportSize({ width: 320, height: 640 });
    await replaceSource(page, '## Two');
    await selectSource(page, [[4, 4]]);
    await t.tool('Heading').click();
    await expect(headingNoteOf(t)).toHaveCount(0);
    const ordinary = await headingMenu.evaluate((menu) => [menu.getBoundingClientRect().left, menu.getBoundingClientRect().right, document.documentElement.clientWidth]);
    expect(ordinary[0]).toBeGreaterThanOrEqual(0);
    expect(ordinary[1]).toBeLessThanOrEqual(ordinary[2]);
    await item('Heading 3').click();
    await expect.poll(t.markdown).toBe('### Two');

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-C: Link inside an existing link selects its destination (toolbar and
// Ctrl+K), changing nothing; the Code block menu marks the language of the
// code block at the selection, follows the caret, Undo and Redo, changes only
// the language, and leaves the same language alone.
const WP02C_SHOTS = process.env.NOTES_WP02C_SHOTS
  ? path.resolve(process.env.NOTES_WP02C_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-c/', import.meta.url));
const LINK_DECLINED_STATUS = 'This link could not be edited safely here; edit its Markdown directly.';
const WP02C_LINK = 'Read [Project documentation](https://example.com "Docs") first.\n\nAlso [a guide][ref].\n\n[ref]: https://example.org';
const WP02C_CODE = 'Intro\n\n```python\nconst greeting = "Hello";\n```\n\nAfter';
// Each Code block menu item: its name, and whether it is current or mixed.
const codeMenuStates = (t) => t.dialog.locator('.notes-cm-popup--menu[aria-label="Code block"] .notes-cm-menu-item')
  .evaluateAll((entries) => entries.map((entry) => [
    entry.querySelector('span').textContent,
    entry.getAttribute('aria-current') === 'true' ? 'current' : entry.dataset.notesState || '',
  ]).filter(([, state]) => state));
const codeNoteOf = (t) => t.dialog.locator('.notes-cm-popup--menu[aria-label="Code block"] .notes-cm-menu-note');

test('UX-WP02-C: Link selects an existing link’s destination; the Code block menu marks and changes an existing block’s language', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02C_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Links Page', content: WP02C_LINK, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const status = t.dialog.locator('.notes-cm-status');
    const destination = [at(WP02C_LINK, 'https://example.com'), at(WP02C_LINK, 'https://example.com', 19)];

    // The toolbar's Link, with the caret in the label: the destination is
    // selected, nothing else changes, focus is back in the source.
    await selectSource(page, [[at(WP02C_LINK, 'Project', 3), at(WP02C_LINK, 'Project', 3)]]);
    await t.tool('Link').click();
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [destination] });
    await expect(t.editor).toBeFocused();
    expect(await t.markdown()).toBe(WP02C_LINK);
    await expect(t.tool('Undo')).toBeDisabled();
    await expect(status).toHaveText('');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02C_SHOTS, 'link-destination-selected.png') });
    // Merely invoking Link leaves the dialog clean: it closes with no prompt.
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();
    await t.open(note);
    await t.editor.click();

    // Ctrl+K with the caret in the destination, then a partial label selection.
    await selectSource(page, [[at(WP02C_LINK, 'example.com', 3), at(WP02C_LINK, 'example.com', 3)]]);
    await page.keyboard.press('Control+k');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [destination] });
    await selectSource(page, [[at(WP02C_LINK, 'documentation', 6), at(WP02C_LINK, 'Project', 2)]]);
    await page.keyboard.press('Control+k');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [destination] });
    expect(await t.markdown()).toBe(WP02C_LINK);
    await expect(t.tool('Undo')).toBeDisabled();
    // Typing replaces only the destination; the title stays.
    await page.keyboard.type('https://example.org/guide');
    const replaced = WP02C_LINK.replace('https://example.com', 'https://example.org/guide');
    await expect.poll(t.markdown).toBe(replaced);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02C_SHOTS, 'link-destination-replaced.png') });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02C_LINK);

    // A reference link is declined, never wrapped in another link.
    await selectSource(page, [[at(WP02C_LINK, 'guide', 2), at(WP02C_LINK, 'guide', 2)]]);
    await page.keyboard.press('Control+k');
    await expect(status).toHaveText(LINK_DECLINED_STATUS);
    expect(await t.markdown()).toBe(WP02C_LINK);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[at(WP02C_LINK, 'guide', 2), at(WP02C_LINK, 'guide', 2)]] });

    // Ordinary link creation is unchanged.
    await freshSource(page, t, 'see site', 4);
    await t.tool('Link').click();
    await expect.poll(t.markdown).toBe('see [site](https://)');
    await page.keyboard.type('https://example.com/a');
    await expect.poll(t.markdown).toBe('see [site](https://example.com/a)');
    // …and the link just made is now an existing one.
    await page.keyboard.press('Home');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('Control+k');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[11, 32]] });
    await expect.poll(t.markdown).toBe('see [site](https://example.com/a)');

    // ── Code block language ──
    const codeMenu = t.dialog.getByRole('menu', { name: 'Code block' });
    const codeTrigger = t.toolbar.getByRole('button', { name: /^Code block/ });
    const item = (name) => codeMenu.getByRole('menuitem', { name, exact: true });
    const body = (offset = 0) => at(WP02C_CODE, 'greeting', offset);
    await replaceSource(page, WP02C_CODE);
    await selectSource(page, [[body(3), body(3)]]);
    await expect(codeTrigger).toHaveAccessibleName('Code block language (python)');
    await expect.poll(() => codeMenuStates(t)).toEqual([['Python', 'current']]);
    // The menu opens on its first item, and the keyboard moves through it.
    await codeTrigger.click();
    await expect(codeMenu).toBeVisible();
    await expect(item('Plain text')).toBeFocused();
    await expect(item('Python')).toHaveAttribute('aria-current', 'true');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02C_SHOTS, 'code-language-marked.png') });
    await page.keyboard.press('ArrowDown');
    await expect(item('JavaScript')).toBeFocused();
    await page.keyboard.press('Enter');
    const js = WP02C_CODE.replace('```python', '```js');
    await expect.poll(t.markdown).toBe(js);
    await expect(t.editor).toBeFocused();
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[body(3) - 4, body(3) - 4]] });
    await expect.poll(() => codeMenuStates(t)).toEqual([['JavaScript', 'current']]);
    // Highlighting follows the new language: `const` is a JavaScript keyword.
    const keyword = t.dialog.locator('#content-editor .cm-line', { hasText: 'greeting' }).locator('span', { hasText: /^const$/ });
    await expect(keyword).toHaveCount(1);
    const plainColor = await t.editor.evaluate((node) => getComputedStyle(node).color);
    await expect.poll(() => keyword.evaluate((node) => getComputedStyle(node).color)).not.toBe(plainColor);
    await codeTrigger.click();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02C_SHOTS, 'code-language-changed.png') });
    // The same language again: no change, no Undo step.
    await item('JavaScript').click();
    await expect.poll(t.markdown).toBe(js);
    // Undo and Redo restore the source, and the menu follows them.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP02C_CODE);
    await expect.poll(() => codeMenuStates(t)).toEqual([['Python', 'current']]);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(js);
    await expect.poll(() => codeMenuStates(t)).toEqual([['JavaScript', 'current']]);

    // Plain text removes only the language; it is then marked current.
    await codeTrigger.click();
    await item('Plain text').click();
    const none = WP02C_CODE.replace('```python', '```');
    await expect.poll(t.markdown).toBe(none);
    await expect.poll(() => codeMenuStates(t)).toEqual([['Plain text', 'current']]);
    await expect(codeTrigger).toHaveAccessibleName('Code block language (none)');
    await codeTrigger.click();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02C_SHOTS, 'code-no-language-marked.png') });
    await item('Plain text').click();
    await expect.poll(t.markdown).toBe(none);

    // The menu follows the caret: outside the block nothing is marked.
    await page.keyboard.press('Control+End');
    await expect.poll(() => codeMenuStates(t)).toEqual([]);
    await expect(codeTrigger).toHaveAccessibleName('Code block');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await expect.poll(() => codeMenuStates(t)).toEqual([['Plain text', 'current']]);

    // An unknown language is said honestly; blocks that differ are mixed.
    const mixed = '```rust\nfn main() {}\n```\n\n```py\nx = 1\n```\n\n```javascript\ny\n```';
    await replaceSource(page, mixed);
    await selectSource(page, [[at(mixed, 'fn'), at(mixed, 'fn')]]);
    await expect.poll(() => codeMenuStates(t)).toEqual([]);
    await expect(codeNoteOf(t)).toHaveText('Current language: rust (not highlighted)');
    await selectSource(page, [[at(mixed, 'x ='), at(mixed, 'x =')], [at(mixed, '\ny', 1), at(mixed, '\ny', 1)]], 1);
    await expect.poll(() => codeMenuStates(t)).toEqual([['JavaScript', 'mixed'], ['Python', 'mixed']]);
    await expect(codeNoteOf(t)).toBeHidden();
    // Both blocks change together, as one Undo step; the same block once.
    await codeTrigger.click();
    await item('Shell').click();
    const shell = mixed.replace('```py', '```bash').replace('```javascript', '```bash');
    await expect.poll(t.markdown).toBe(shell);
    expect(await selectionNow(page)).toMatchObject({ main: 1 });
    await expect.poll(() => codeMenuStates(t)).toEqual([['Shell', 'current']]);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(mixed);
    // A block and ordinary text: declined.
    const between = at(mixed, '```\n\n```py', 4);
    await selectSource(page, [[at(mixed, 'x ='), at(mixed, 'x =')], [between, between]]);
    await expect.poll(() => codeMenuStates(t)).toEqual([['Python', 'mixed']]);
    await codeTrigger.click();
    await item('CSS').click();
    await expect(status).toHaveText('This code block’s language could not be changed safely here; edit its Markdown directly.');
    expect(await t.markdown()).toBe(mixed);

    // Narrow screens: the note wraps to the options' width, never widening
    // or moving the menu; every option stays readable and reachable.
    const menuGeometry = () => codeMenu.evaluate((menu) => {
      const box = menu.getBoundingClientRect();
      return {
        left: Math.round(box.left),
        right: Math.round(box.right),
        viewport: document.documentElement.clientWidth,
        clipped: [...menu.querySelectorAll('.notes-cm-menu-item, .notes-cm-menu-note:not([hidden])')]
          .filter((entry) => entry.scrollWidth > entry.clientWidth + 1 || entry.getBoundingClientRect().right > box.right + 0.5).length,
      };
    });
    for (const [name, viewport] of [['390', { width: 390, height: 640 }], ['320', { width: 320, height: 640 }]]) {
      await page.setViewportSize(viewport);
      await selectSource(page, [[between, between]]);
      await codeTrigger.click();
      await expect(codeNoteOf(t)).toBeHidden();
      const plain = await menuGeometry();
      await page.keyboard.press('Escape');
      await selectSource(page, [[at(mixed, 'fn'), at(mixed, 'fn')]]);
      await codeTrigger.click();
      await expect(codeMenu).toBeVisible();
      await expect(codeNoteOf(t)).toHaveText('Current language: rust (not highlighted)');
      const noted = await menuGeometry();
      expect(noted, name).toEqual(plain);
      expect(noted.clipped, name).toBe(0);
      // The menu is wholly on screen at both widths (at 320px its placement
      // under the trigger is moved back inside since UX-WP02-C-F1).
      expect(noted.left, name).toBeGreaterThanOrEqual(0);
      expect(noted.right, name).toBeLessThanOrEqual(noted.viewport);
      await page.keyboard.press('End');
      await expect(item('YAML')).toBeFocused();
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP02C_SHOTS, `code-menu-narrow-${name}.png`) });
      await page.keyboard.press('Escape');
      await expect(codeMenu).toBeHidden();
    }
    await page.setViewportSize({ width: 1280, height: 720 });

    // The help describes both commands as they now behave.
    const h = help(t);
    await h.expand();
    await page.mouse.move(0, 0);
    await h.choose('link');
    await expect(h.current.locator('.notes-cm-help-description')).toHaveText(/With the cursor in a link, select its destination to replace it\.$/);
    await h.choose('codeBlock');
    await expect(h.current.locator('.notes-cm-help-description')).toHaveText('Put lines in a code block. In one, the menu marks its language; change only that, or pick Plain text for none.');

    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-C-F1: the Code block menu stays readable inside the Notes dialog at
// 320px; a selection around a fence, several selections for a new block, and
// a defined shortcut reference are declined; bracketed text no definition
// matches becomes a link's label again.
const WP02CF1_SHOTS = process.env.NOTES_WP02CF1_SHOTS
  ? path.resolve(process.env.NOTES_WP02CF1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-c-f1/', import.meta.url));
const CODE_DECLINED_STATUS = 'This code block’s language could not be changed safely here; edit its Markdown directly.';
// Where the open Code block menu's labels and note are drawn, against the
// part of the screen they can be seen in: the viewport cut by every ancestor
// that clips (the dialog, its body), read past the editor's shadow root; and
// against the menu's own box, which clips its contents too.
const codeMenuFit = (t) => t.dialog.locator('.notes-cm-popup--menu[aria-label="Code block"]').evaluate((menu) => {
  const bounds = { left: 0, right: document.documentElement.clientWidth };
  for (let node = menu.parentElement ?? menu.getRootNode().host; node; node = node.parentElement ?? node.getRootNode().host) {
    if (getComputedStyle(node).overflowX === 'visible' && getComputedStyle(node).overflowY === 'visible') continue;
    const start = node.getBoundingClientRect().left + node.clientLeft;
    bounds.left = Math.max(bounds.left, start);
    bounds.right = Math.min(bounds.right, start + node.clientWidth);
  }
  const box = menu.getBoundingClientRect();
  const inner = { left: box.left + menu.clientLeft, right: box.left + menu.clientLeft + menu.clientWidth };
  const parts = [...menu.querySelectorAll('.notes-cm-menu-item > span, .notes-cm-menu-note:not([hidden])')];
  const outside = parts.filter((part) => {
    const range = document.createRange();
    range.selectNodeContents(part);
    return [...range.getClientRects()].some((rect) => rect.width > 0 && (rect.left < Math.max(bounds.left, inner.left) - 0.5
      || rect.right > Math.min(bounds.right, inner.right) + 0.5));
  }).map((part) => part.textContent);
  return {
    outside,
    labels: parts.length,
    menuInside: box.left >= bounds.left - 0.5 && box.right <= bounds.right + 0.5,
    scrollsSideways: menu.scrollWidth > menu.clientWidth + 1,
    scrollsDown: menu.scrollHeight > menu.clientHeight,
    // The note, when shown, is wholly within the menu's visible height.
    noteShown: [...menu.querySelectorAll('.notes-cm-menu-note:not([hidden])')].every((note) => {
      const rect = note.getBoundingClientRect();
      const top = box.top + menu.clientTop;
      return rect.top >= top - 0.5 && rect.bottom <= top + menu.clientHeight + 0.5;
    }),
  };
});

test('UX-WP02-C-F1: the Code block menu fits at 320px; fences, several selections and references are read whole before Code block and Link', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02CF1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const status = t.dialog.locator('.notes-cm-status');
    const codeMenu = t.dialog.getByRole('menu', { name: 'Code block' });
    const codeTrigger = t.toolbar.getByRole('button', { name: /^Code block/ });
    const item = (name) => codeMenu.getByRole('menuitem', { name, exact: true });
    const longName = 'averyveryverylonglanguagenamethatkeepsgoing';
    const menuDoc = `Ordinary text here.\n\n\`\`\`python\nx = 1\n\`\`\`\n\n\`\`\`rust\nfn main() {}\n\`\`\`\n\n\`\`\`js\ny\n\`\`\`\n\n\`\`\`${longName}\nz\n\`\`\`\n\n\`\`\`haskell\nw\n\`\`\``;
    const menuNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Menu Page', content: menuDoc, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();

    // ── F1: every label and note readable, at 320, 390 and desktop widths ──
    const caret = (needle) => [at(menuDoc, needle, 1), at(menuDoc, needle, 1)];
    const contexts = [
      ['ordinary', [caret('Ordinary')], 0, null, []],
      ['known', [caret('x = 1')], 0, null, [['Python', 'current']]],
      ['unknown', [caret('fn main')], 0, 'Current language: rust (not highlighted)', []],
      ['mixed', [caret('x = 1'), caret('\ny\n'), caret('fn main')], 1, 'Some selected code blocks: rust (not highlighted)', [['JavaScript', 'mixed'], ['Python', 'mixed']]],
      ['long', [caret('\nz\n'), caret('fn main'), caret('\nw\n')], 0, 'Some selected code blocks: rust, averyveryverylonglangua…, haskell (not highlighted)', []],
    ];
    for (const [width, height] of [[320, 640], [390, 640], [1280, 720]]) {
      await page.setViewportSize({ width, height });
      await t.open(menuNote);
      await t.editor.click();
      for (const [name, ranges, main, note, marks] of contexts) {
        const label = `${width} ${name}`;
        await selectSource(page, ranges, main);
        const before = await selectionNow(page);
        await expect.poll(() => codeMenuStates(t), label).toEqual(marks);
        const triggerBox = await codeTrigger.boundingBox();
        await codeTrigger.click();
        await expect(codeMenu).toBeVisible();
        await expect(item('Plain text')).toBeFocused();
        if (note) await expect(codeNoteOf(t)).toHaveText(note);
        else await expect(codeNoteOf(t)).toBeHidden();
        const fit = await codeMenuFit(t);
        expect(fit.outside, label).toEqual([]);
        // Nine options' names, eight language ids, and the note when shown.
        expect(fit.labels, label).toBe(17 + (note ? 1 : 0));
        expect(fit.menuInside, label).toBe(true);
        expect(fit.scrollsSideways, label).toBe(false);
        expect(fit.noteShown, label).toBe(true);
        await expect(item('Plain text')).toBeInViewport({ ratio: 1 });
        // The trigger did not move; the source selection did not change.
        expect(await codeTrigger.boundingBox(), label).toEqual(triggerBox);
        expect(await selectionNow(page), label).toEqual(before);
        if (width === 320) {
          await page.mouse.move(0, 0);
          await page.screenshot({ path: path.join(WP02CF1_SHOTS, `code-menu-320-${name}.png`) });
        }
        // Every option is reachable from the keyboard, the last scrolled into view.
        await page.keyboard.press('ArrowDown');
        await expect(item('JavaScript')).toBeFocused();
        await page.keyboard.press('End');
        await expect(item('YAML')).toBeFocused();
        await expect(item('YAML')).toBeInViewport();
        expect((await codeMenuFit(t)).outside, `${label} after End`).toEqual([]);
        await page.keyboard.press('ArrowUp');
        await expect(item('Shell')).toBeFocused();
        await page.keyboard.press('Home');
        await expect(item('Plain text')).toBeFocused();
        await page.keyboard.press('Escape');
        await expect(codeMenu).toBeHidden();
        await expect(codeTrigger).toBeFocused();
        expect(await selectionNow(page), label).toEqual(before);
        expect(await codeTrigger.boundingBox(), label).toEqual(triggerBox);
      }
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      await expect(t.confirmation).toBeHidden();
    }

    // At 320px a choice from the fitted menu still changes the language.
    await page.setViewportSize({ width: 320, height: 640 });
    await t.open(menuNote);
    await t.editor.click();
    await selectSource(page, [caret('x = 1')]);
    await codeTrigger.click();
    await item('JavaScript').click();
    await expect.poll(t.markdown).toBe(menuDoc.replace('```python', '```js'));
    await expect(t.editor).toBeFocused();
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[at(menuDoc, 'x = 1', 1) - 4, at(menuDoc, 'x = 1', 1) - 4]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(menuDoc);
    await t.close.click();
    await expect(t.confirmation).toBeHidden();
    await page.setViewportSize({ width: 1280, height: 720 });

    // A declined command: the same source, selections and primary; no Undo
    // step (the note was just opened, so Undo stays unavailable).
    const expectDeclinedHere = async (source, expected, message) => {
      await expect(status).toHaveText(message);
      expect(await t.markdown()).toBe(source);
      expect(await selectionNow(page)).toEqual(expected);
      await expect(t.tool('Undo')).toBeDisabled();
      await expect(t.editor).toBeFocused();
    };
    const openWith = async (title, source) => {
      const note = t.noteService.createNote({ chapterId: t.chapter.id, title, content: source, projectIds: [t.project.id] });
      await t.visit();
      await t.open(note);
      await t.editor.click();
      return note;
    };
    const closeClean = async () => {
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      await expect(t.confirmation).toBeHidden();
    };

    // ── F2: a selection holding a whole fence and text around it ──
    const fenced = 'Ordinary text before.\n\n```python\nprint("Hello")\n```\n\nOrdinary text after.';
    await openWith('Fence Page', fenced);
    for (const range of [[0, fenced.length], [fenced.length, 0], [0, at(fenced, '```\n\nOrdinary', 3)], [at(fenced, '```python'), fenced.length]]) {
      const expected = { main: 0, ranges: [range] };
      await selectSource(page, [range]);
      // Read as the fence's language, mixed with the text: never as plain text.
      await expect.poll(() => codeMenuStates(t)).toEqual([['Python', 'mixed']]);
      await codeTrigger.click();
      await item('JavaScript').click();
      await expectDeclinedHere(fenced, expected, CODE_DECLINED_STATUS);
    }
    // The whole fence alone still changes its language.
    await selectSource(page, [[at(fenced, '```python'), at(fenced, '```\n\nOrdinary', 3)]]);
    await expect.poll(() => codeMenuStates(t)).toEqual([['Python', 'current']]);
    await codeTrigger.click();
    await item('JavaScript').click();
    await expect.poll(t.markdown).toBe(fenced.replace('```python', '```js'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(fenced);
    await closeClean();

    // ── F4: a new block for several selections is declined ──
    const two = 'one\n\ntwo';
    await openWith('Two Page', two);
    for (const main of [1, 0]) {
      await selectSource(page, [[0, 3], [8, 5]], main);
      await codeTrigger.click();
      await item('JavaScript').click();
      await expectDeclinedHere(two, { main, ranges: [[0, 3], [8, 5]] }, CODE_DECLINED_STATUS);
    }
    // One selection still makes a block.
    await selectSource(page, [[0, 3]]);
    await codeTrigger.click();
    await item('JavaScript').click();
    await expect.poll(t.markdown).toBe('```js\none\n```\n\ntwo');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(two);
    await closeClean();

    // ── F3: bracketed text no definition matches is a link's label ──
    await openWith('Bracket Page', '[x]');
    await selectSource(page, [[0, 3]]);
    await page.keyboard.press('Control+k');
    await expect.poll(t.markdown).toBe('[[x]](https://)');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[6, 14]] });
    await page.keyboard.type('https://example.com');
    await expect.poll(t.markdown).toBe('[[x]](https://example.com)');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02CF1_SHOTS, 'link-literal-brackets.png') });
    // The renderer shows it as a link labelled [x].
    const { renderMarkdown } = createMarkdownRenderer();
    expect(renderMarkdown('[[x]](https://example.com)')).toContain('>[x]</a>');
    expect(renderMarkdown('[x]')).toContain('<p>[x]</p>');
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();

    // A shortcut reference with a definition (any case) stays protected.
    const defined = '[X]\n\n[x]: https://example.com';
    await openWith('Reference Page', defined);
    for (const range of [[0, 3], [1, 1], [3, 0]]) {
      await selectSource(page, [range]);
      await page.keyboard.press('Control+k');
      await expectDeclinedHere(defined, { main: 0, ranges: [range] }, LINK_DECLINED_STATUS);
    }
    await t.tool('Link').click();
    await expectDeclinedHere(defined, { main: 0, ranges: [[3, 0]] }, LINK_DECLINED_STATUS);
    expect(renderMarkdown(defined)).toContain('<a href="https://example.com">X</a>');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02CF1_SHOTS, 'link-reference-declined.png') });
    await closeClean();

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-C-F2: a link labelled with bracketed text (`[[x]](dest)`), which
// the parse reads as `[x]` beside separate text, is never broken by Link: a
// caret or selection anywhere in it is declined, leaving the source, every
// selection, the history and the dialog's unsaved state exactly as they were.
const WP02CF2_SHOTS = process.env.NOTES_WP02CF2_SHOTS
  ? path.resolve(process.env.NOTES_WP02CF2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-c-f2/', import.meta.url));
// Marks the editor's current state, then whether it is still that very state
// (no transaction of any kind dispatched since).
const markState = (page) => page.evaluate(() => {
  window.__notesMarkedState = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view.state;
});
const stateKept = (page) => page.evaluate(() => (
  document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view.state === window.__notesMarkedState));

test('UX-WP02-C-F2: Link never makes a link inside a link labelled with bracketed text', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02CF2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const status = t.dialog.locator('.notes-cm-status');
    const linked = '[[x]](https://example.com)';
    const literal = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Bracket Page', content: '[x]', projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(literal);
    await t.editor.click();

    // Literal [x] still becomes the label of a new link.
    await selectSource(page, [[0, 3]]);
    await t.tool('Link').click();
    await expect.poll(t.markdown).toBe('[[x]](https://)');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[6, 14]] });
    await page.keyboard.type('https://example.com');
    await expect.poll(t.markdown).toBe(linked);
    expect(renderMarkdown(linked)).toContain('<a href="https://example.com">[x]</a>');

    // Each Link in it, from the toolbar or Ctrl+K, is declined: no
    // transaction at all, so the source, selections, primary and history stay.
    const declinedIn = async (source, ranges, main, invoke) => {
      await selectSource(page, ranges, main);
      const expected = await selectionNow(page);
      await markState(page);
      if (invoke === 'toolbar') await t.tool('Link').click();
      else await page.keyboard.press('Control+k');
      await expect(status).toHaveText(LINK_DECLINED_STATUS);
      expect(await stateKept(page)).toBe(true);
      expect(await t.markdown()).toBe(source);
      expect(await selectionNow(page)).toEqual(expected);
      await expect(t.editor).toBeFocused();
      expect(renderMarkdown(await t.markdown())).toContain('<a href="https://example.com">[x]</a>');
    };
    await declinedIn(linked, [[2, 2]], 0, 'toolbar');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02CF2_SHOTS, 'link-bracket-label-declined.png') });
    await declinedIn(linked, [[8, 8]], 0, 'ctrl+k');
    await declinedIn(linked, [[2, 3]], 0, 'toolbar');
    await declinedIn(linked, [[2, 3]], 0, 'ctrl+k');
    await declinedIn(linked, [[3, 2]], 0, 'ctrl+k');
    await declinedIn(linked, [[0, linked.length]], 0, 'toolbar');
    await declinedIn(linked, [[0, 0], [12, 8]], 0, 'ctrl+k');
    expect(await t.markdown()).toBe(linked);

    // The draft stays unsaved, and its history is the creation then the typing.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.dialog).toBeVisible();
    await t.editor.focus();
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('[[x]](https://)');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe('[x]');
    await expect(t.tool('Undo')).toBeDisabled();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    // A saved note: refusals leave it clean; an ordinary link beside it still
    // has its destination selected, as a selection only.
    const saved = `Read ${linked} and [Docs](https://d.com) now.`;
    const savedNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Saved Bracket Page', content: saved, projectIds: [t.project.id] });
    await t.visit();
    await t.open(savedNote);
    await t.editor.click();
    await declinedIn(saved, [[at(saved, 'x]'), at(saved, 'x]')]], 0, 'toolbar');
    await declinedIn(saved, [[at(saved, 'example'), at(saved, 'example')]], 0, 'ctrl+k');
    await declinedIn(saved, [[at(saved, 'x]'), at(saved, 'x]', 1)]], 0, 'ctrl+k');
    await expect(t.tool('Undo')).toBeDisabled();
    await selectSource(page, [[at(saved, 'Docs', 2), at(saved, 'Docs', 2)]]);
    await page.keyboard.press('Control+k');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[at(saved, 'https://d.com'), at(saved, 'https://d.com', 13)]] });
    expect(await t.markdown()).toBe(saved);
    await expect(t.tool('Undo')).toBeDisabled();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// UX-WP02-C-F3: a bracketed label the parse reads as a full or collapsed
// reference (`[[x][y]](dest)`, `[[x][]](dest)`) is protected as F2's are: Link
// declines anywhere in the outer link, from the toolbar or Ctrl+K, with no
// transaction, keeping the draft's unsaved state and a saved note clean.
const WP02CF3_SHOTS = process.env.NOTES_WP02CF3_SHOTS
  ? path.resolve(process.env.NOTES_WP02CF3_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-ux-wp02-c-f3/', import.meta.url));

test('UX-WP02-C-F3: Link never breaks a link labelled with adjacent or collapsed bracket groups', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP02CF3_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const status = t.dialog.locator('.notes-cm-status');
    const full = '[[x][y]](https://example.com)';
    const collapsed = '[[x][]](https://example.com)';
    expect(renderMarkdown(full)).toContain('<a href="https://example.com">[x][y]</a>');
    expect(renderMarkdown(collapsed)).toContain('<a href="https://example.com">[x][]</a>');
    const draftNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Adjacent Page', content: full, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);

    const declinedIn = async (source, label, ranges, main, invoke) => {
      await selectSource(page, ranges, main);
      const expected = await selectionNow(page);
      await markState(page);
      if (invoke === 'toolbar') await t.tool('Link').click();
      else await page.keyboard.press('Control+k');
      await expect(status).toHaveText(LINK_DECLINED_STATUS);
      expect(await stateKept(page)).toBe(true);
      expect(await t.markdown()).toBe(source);
      expect(await selectionNow(page)).toEqual(expected);
      await expect(t.editor).toBeFocused();
      expect(renderMarkdown(await t.markdown())).toContain(`<a href="https://example.com">${label}</a>`);
    };

    // A dirty draft: one typed step after the link, then every refusal.
    await t.visit();
    await t.open(draftNote);
    await t.editor.click();
    await selectSource(page, [[full.length, full.length]]);
    await page.keyboard.type(' ok');
    const draft = `${full} ok`;
    await expect.poll(t.markdown).toBe(draft);
    // The reported reproductions: a caret at 12 with Ctrl+K, at 1 with the toolbar.
    await declinedIn(draft, '[x][y]', [[12, 12]], 0, 'ctrl+k');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02CF3_SHOTS, 'link-adjacent-labels-declined.png') });
    await declinedIn(draft, '[x][y]', [[1, 1]], 0, 'toolbar');
    await declinedIn(draft, '[x][y]', [[4, 6]], 0, 'toolbar');
    await declinedIn(draft, '[x][y]', [[20, 9]], 0, 'ctrl+k');
    await declinedIn(draft, '[x][y]', [[0, full.length]], 0, 'toolbar');
    await declinedIn(draft, '[x][y]', [[draft.length - 2, draft.length], [12, 12]], 0, 'ctrl+k');
    await declinedIn(draft, '[x][y]', [[draft.length - 2, draft.length], [5, 5]], 1, 'toolbar');
    // Still dirty, and its history is only the typing.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
    await expect(t.dialog).toBeVisible();
    await t.editor.focus();
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(full);
    await expect(t.tool('Undo')).toBeDisabled();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    // A saved note: the collapsed label is declined and the note stays clean;
    // an ordinary link beside it still has its destination selected only.
    const saved = `Read ${collapsed} and [Docs](https://d.com) now.`;
    const savedNote = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Collapsed Page', content: saved, projectIds: [t.project.id] });
    await t.visit();
    await t.open(savedNote);
    await t.editor.click();
    await declinedIn(saved, '[x][]', [[at(saved, '[]', 1), at(saved, '[]', 1)]], 0, 'toolbar');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP02CF3_SHOTS, 'link-collapsed-label-declined.png') });
    await declinedIn(saved, '[x][]', [[at(saved, 'example'), at(saved, 'example')]], 0, 'ctrl+k');
    await declinedIn(saved, '[x][]', [[at(saved, 'x]'), at(saved, 'x]', 1)]], 0, 'ctrl+k');
    await declinedIn(saved, '[x][]', [[at(saved, 'Docs', 1), at(saved, 'Docs', 1)], [at(saved, 'x]'), at(saved, 'x]')]], 0, 'toolbar');
    await expect(t.tool('Undo')).toBeDisabled();
    await selectSource(page, [[at(saved, 'Docs', 2), at(saved, 'Docs', 2)]]);
    await page.keyboard.press('Control+k');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[at(saved, 'https://d.com'), at(saved, 'https://d.com', 13)]] });
    expect(await t.markdown()).toBe(saved);
    await expect(t.tool('Undo')).toBeDisabled();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    expect(await violations()).toEqual([]);
    expect(t.log.posts).toHaveLength(0);
  });
});

// WP03A: Horizontal rule. A toolbar button in the Insert group inserts `---`
// on a line of its own after the caret's paragraph (never a Setext heading),
// as one Undo step that keeps the selection and focus; a refusal says why and
// changes nothing. Its help names it and shows `---`; no shortcut is claimed.
const WP03A_SHOTS = fileURLToPath(new URL('../../test-results/notes-wp03a/', import.meta.url));
const dirtyNow = (t) => t.dialog.locator('#note-form').evaluate((form) => !form.__creatorCrateNotesEditor.bodyUnchanged());

test('WP03A: Horizontal rule inserts a rule safely from the toolbar, with its help, Undo, dirty state and save', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03A_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const source = 'Intro line\nstill intro\n\n- item\n\nOutro  \ntrailing';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Rule Page', content: source, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();

    // The button: in the Insert group after Code block, its styled tooltip and
    // help, no shortcut claimed, no pressed state.
    const rule = t.tool('Horizontal rule');
    await expect(rule).toBeVisible();
    expect(await t.toolbar.getByRole('group', { name: 'Insert' }).getByRole('button').evaluateAll((buttons) => buttons
      .map((button) => button.getAttribute('aria-label')))).toEqual(['Link', 'Inline code', 'Code block', 'Horizontal rule']);
    expect(await rule.evaluate((button) => ({
      tooltip: button.dataset.tooltip,
      title: button.getAttribute('title'),
      keys: button.getAttribute('aria-keyshortcuts'),
      pressed: button.getAttribute('aria-pressed'),
      described: (button.getAttribute('aria-describedby') || '').split(' ')
        .map((id) => button.ownerDocument.getElementById(id)?.textContent ?? ''),
    }))).toEqual({
      tooltip: 'Horizontal rule',
      title: null,
      keys: null,
      pressed: null,
      described: [
        'Insert a line between sections, after the current paragraph or heading or on the current blank line. Lists, quotes and code are left unchanged.',
        'Markdown:---',
      ],
    });
    expect(await dirtyNow(t)).toBe(false);

    // In the first paragraph: the rule follows the whole paragraph; the caret,
    // focus and the rest of the source stay; one Undo step; dirty.
    const caret = source.indexOf('intro') + 2;
    await selectSource(page, [[caret, caret]]);
    expect(await dirtyNow(t)).toBe(false);
    await rule.click();
    const ruled = source.replace('still intro\n', 'still intro\n\n---\n');
    await expect.poll(t.markdown).toBe(ruled);
    expect(renderMarkdown(ruled)).toContain('<p>Intro line<br />\nstill intro</p>\n<hr />\n<ul>');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(true);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03A_SHOTS, 'rule-inserted-dialog.png') });

    // Undo back to the saved source is clean again; Redo reapplies it.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
    expect(await dirtyNow(t)).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(ruled);
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(source);
    expect(await dirtyNow(t)).toBe(false);

    // In a list item: declined, said, nothing changed or recorded; still clean.
    const item = source.indexOf('item') + 2;
    await selectSource(page, [[item, item]]);
    await rule.click();
    await expect(t.dialog.locator('.notes-cm-status')).toHaveText('A horizontal rule could not be inserted safely here; edit its Markdown directly.');
    expect(await t.markdown()).toBe(source);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[item, item]] });
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(false);

    // A caret on a rule shows its help topic.
    await selectSource(page, [[caret, caret]]);
    await rule.click();
    await expect.poll(t.markdown).toBe(ruled);
    const onRule = ruled.indexOf('---') + 2;
    await selectSource(page, [[onRule, onRule]]);
    const help = t.dialog.locator('.notes-cm-help');
    if (await help.locator('.notes-cm-help-toggle').getAttribute('aria-expanded') !== 'true') {
      await help.locator('.notes-cm-help-toggle').click();
      await selectSource(page, [[onRule, onRule]]);
    }
    await expect(help.locator('.notes-cm-help-topic[data-current]')).toHaveAttribute('data-topic', 'rule');
    await expect(help.locator('.notes-cm-help-topic[data-current] .notes-cm-help-name')).toHaveText('Horizontal rule');

    // At a narrow width the toolbar still shows every control, rule included.
    await page.setViewportSize({ width: 360, height: 760 });
    await expect(rule).toBeVisible();
    const fit = await t.toolbar.evaluate((toolbar) => {
      const box = toolbar.getBoundingClientRect();
      return [...toolbar.querySelectorAll('.notes-cm-button')].every((button) => {
        const b = button.getBoundingClientRect();
        return b.width > 0 && b.left >= box.left - 0.5 && b.right <= box.right + 0.5;
      });
    });
    expect(fit).toBe(true);
    await page.mouse.move(0, 0);
    await t.toolbar.screenshot({ path: path.join(WP03A_SHOTS, 'toolbar-360.png') });
    await page.setViewportSize({ width: 1280, height: 900 });

    // Saved: the rule and the source's own whitespace, with LF line ends.
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(note).content).toBe(ruled);
    expect(t.saved(note).content).not.toContain('\r');
    expect(t.saved(note).content).toContain('Outro  \ntrailing');
    await t.kept();
    expect(await violations()).toEqual([]);
  });
});

// WP03A-F1: where raw HTML makes CodeMirror's blocks differ from the
// renderer's (which reads it as text), the rule is refused: the source,
// selection, history and dirty state are kept and nothing is saved.
const ruleView = (page) => page.evaluate(() => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  window.__wp03aF1State = view.state;
});
const ruleViewKept = (page) => page.evaluate(() => (
  document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view.state === window.__wp03aF1State
));

test('WP03A-F1: Horizontal rule is refused where raw HTML makes rendered boundaries uncertain', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    const cases = [
      // A: CreatorCrate renders the fence as open to the end.
      { title: 'Rule HTML Fence', source: '<div>\n```\nx\n\n', caret: '<div>\n```\nx\n\n'.length, rendered: '<p>&lt;div&gt;</p>\n<pre><code>x\n\n</code></pre>\n' },
      // B: one rendered paragraph with a hard break.
      { title: 'Rule HTML Paragraph', source: 'a  \n<div>', caret: 1, rendered: '<p>a<br />\n&lt;div&gt;</p>\n' },
    ];
    const notes = cases.map((c) => t.noteService.createNote({ chapterId: t.chapter.id, title: c.title, content: c.source, projectIds: [t.project.id] }));
    await t.visit();
    for (const [index, c] of cases.entries()) {
      expect(renderMarkdown(c.source)).toBe(c.rendered);
      await t.open(notes[index]);
      await t.editor.click();
      expect(await t.markdown()).toBe(c.source);

      // Clean: refused, said, nothing changed or recorded.
      await selectSource(page, [[c.caret, c.caret]]);
      await ruleView(page);
      await t.tool('Horizontal rule').click();
      await expect(t.dialog.locator('.notes-cm-status')).toHaveText('A horizontal rule could not be inserted safely here; edit its Markdown directly.');
      expect(await t.markdown(), c.title).toBe(c.source);
      expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[c.caret, c.caret]] });
      expect(await ruleViewKept(page), c.title).toBe(true);
      expect(await dirtyNow(t)).toBe(false);
      await expect(t.editor).toBeFocused();

      // Dirty from an earlier edit: still refused, still dirty, and one Undo
      // (the earlier edit's own) is clean again.
      await selectSource(page, [[0, 0]]);
      await page.keyboard.type('z');
      await expect.poll(t.markdown).toBe(`z${c.source}`);
      expect(await dirtyNow(t)).toBe(true);
      await selectSource(page, [[c.caret + 1, c.caret + 1]]);
      await ruleView(page);
      await t.tool('Horizontal rule').click();
      expect(await t.markdown(), c.title).toBe(`z${c.source}`);
      expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[c.caret + 1, c.caret + 1]] });
      expect(await ruleViewKept(page), c.title).toBe(true);
      expect(await dirtyNow(t)).toBe(true);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(c.source);
      expect(await dirtyNow(t)).toBe(false);

      await t.close.click();
      await expect(t.dialog).toBeHidden();
      expect(t.saved(notes[index]).content).toBe(c.source);
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-1: Heading 5 and 6 in the Heading menu; Go to heading and Go to line
// in a Navigate group of their own. Navigation moves the caret only: the
// source, its history and the dialog's unsaved state stay as they are.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP03B1_SHOTS = process.env.NOTES_WP03B1_SHOTS
  ? path.resolve(process.env.NOTES_WP03B1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-1/', import.meta.url));
const caretFacts = (page) => page.evaluate(() => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const { head } = view.state.selection.main;
  const line = view.state.doc.lineAt(head);
  const scroller = view.scrollDOM.getBoundingClientRect();
  const caret = view.coordsAtPos(head);
  return {
    head,
    line: line.number,
    column: head - line.from,
    ranges: view.state.selection.ranges.length,
    visible: Boolean(caret) && caret.top >= scroller.top - 1 && caret.bottom <= scroller.bottom + 1,
    // How far below the source's top edge the caret's line shows.
    fromTop: caret ? Math.round(caret.top - scroller.top) : null,
    focused: view.hasFocus,
  };
});
const outlineEntries = (t) => t.dialog.locator('.notes-cm-popup--outline .notes-cm-outline-item').evaluateAll((entries) => entries
  .map((entry) => [entry.dataset.level, entry.querySelector('.notes-cm-outline-label').textContent, entry.querySelector('.notes-cm-menu-hint').textContent]));
const WP03B1_NOTE = [
  '# Field guide',
  '',
  'Opening words  ',
  'with a hard break.',
  '',
  '## Notes',
  '',
  ...Array.from({ length: 24 }, (_, i) => `Body line ${i + 1}.`),
  '',
  '```md',
  '# Not a heading',
  '## Also code',
  '```',
  '',
  'Setext section',
  '--------------',
  '',
  '### Deep dive',
  '',
  ...Array.from({ length: 24 }, (_, i) => `More text ${i + 1}.`),
  '',
  '## Notes',
  '',
  '#### Fourth level',
  '##### Fifth level',
  '###### Sixth level with a very long title that keeps going well past the width of any menu on a phone',
  '',
  ...Array.from({ length: 24 }, (_, i) => `Closing text ${i + 1}.`),
  '',
  '## Notes',
].join('\n');

test('WP03B-1: Heading 5 and 6 apply, convert and toggle from the Heading menu, with help, Undo, dirty state and an exact save', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const source = 'Intro  \n\nPlain words\n\n## Two\n\ntail\t';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Heading Page', content: source, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    const item = (name) => headingMenu.getByRole('menuitem', { name, exact: true });
    const status = t.dialog.locator('.notes-cm-status');
    expect(await dirtyNow(t)).toBe(false);

    // The menu: levels 1–6, then Paragraph, in the one Heading menu.
    const caret = at(source, 'words', 2);
    await selectSource(page, [[caret, caret]]);
    await t.tool('Heading').click();
    await expect(headingMenu.getByRole('menuitem')).toHaveText(['Heading 1#', 'Heading 2##', 'Heading 3###', 'Heading 4####', 'Heading 5#####', 'Heading 6######', 'Paragraphtext']);
    await expectHeadingMarks(t, 'Paragraph');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'heading-menu-desktop.png') });

    // Heading 5: applied in place, caret on the same text, one Undo step, dirty.
    await item('Heading 5').click();
    const five = source.replace('Plain words', '##### Plain words');
    await expect.poll(t.markdown).toBe(five);
    expect(renderMarkdown(five)).toContain('<h5>Plain words</h5>');
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret + 6, caret + 6]] });
    await expect(t.editor).toBeFocused();
    await expect(status).toHaveText('');
    await expectHeadingMarks(t, 'Heading 5');
    expect(await dirtyNow(t)).toBe(true);
    // Converted to Heading 6, then its own level toggles it back to text.
    await t.tool('Heading').click();
    await item('Heading 6').click();
    const six = source.replace('Plain words', '###### Plain words');
    await expect.poll(t.markdown).toBe(six);
    await expectHeadingMarks(t, 'Heading 6');
    await t.tool('Heading').click();
    await item('Heading 6').click();
    await expect.poll(t.markdown).toBe(source);
    await expectHeadingMarks(t, 'Paragraph');
    // Undo steps back one change at a time; back at the saved source it is clean.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(six);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(five);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(five);
    expect(await dirtyNow(t)).toBe(true);

    // Mixed: Heading 5 and Heading 2 selected; both marked mixed; Heading 2 converts both.
    await selectSource(page, [[0, five.length]]);
    await expectHeadingMarks(t, null, ['Heading 2', 'Heading 5', 'Paragraph']);
    await t.tool('Heading').click();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'heading-menu-mixed.png') });
    await page.keyboard.press('Escape');
    await expect(headingMenu).toBeHidden();
    await expect(t.tool('Heading')).toBeFocused();
    // Paragraph from Heading 5.
    await selectSource(page, [[caret + 6, caret + 6]]);
    await t.tool('Heading').click();
    await item('Paragraph').click();
    await expect.poll(t.markdown).toBe(source);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(five);

    // Keyboard: the trigger opens on its first level; arrows reach Heading 6.
    await t.tool('Heading').focus();
    await page.keyboard.press('ArrowDown');
    await expect(item('Heading 1')).toBeFocused();
    for (let i = 0; i < 5; i += 1) await page.keyboard.press('ArrowDown');
    await expect(item('Heading 6')).toBeFocused();
    await page.keyboard.press('Enter');
    await expect.poll(t.markdown).toBe(six);
    await expect(t.editor).toBeFocused();

    // Help: the caret in Heading 6 shows the heading topic, at level 6, and
    // the help names levels 1–6.
    const h = help(t);
    await h.expand();
    await selectSource(page, [[caret + 7, caret + 7]]);
    await expectHelp(h, 'heading', 'Level 6');
    await expect(h.current.locator('.notes-cm-help-description')).toContainText('(levels 1–6)');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'heading-6-caret-help.png') });
    // A protected context: heading-like text in code is declined, said and kept.
    const fenced = `${six}\n\n\`\`\`\n##### not\n\`\`\``;
    await replaceSource(page, fenced);
    const inCode = at(fenced, 'not', 1);
    await selectSource(page, [[inCode, inCode]]);
    await t.tool('Heading').click();
    await item('Heading 5').click();
    await expect(status).toHaveText(DECLINED_STATUS);
    expect(await t.markdown()).toBe(fenced);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(six);

    // Saved exactly: LF only, every other line's whitespace as written; reopened as saved.
    expect(t.log.posts).toHaveLength(0);
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.saved(note).content).toBe(six);
    expect(t.saved(note).content).not.toContain('\r');
    expect(t.saved(note).content).toContain('Intro  \n');
    expect(t.saved(note).content.endsWith('tail\t')).toBe(true);
    await t.open(note);
    await expect.poll(t.markdown).toBe(six);
    expect(await dirtyNow(t)).toBe(false);
    await t.kept();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1: Go to heading lists the parsed headings in order and moves only the caret, clean or dirty, following every edit', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Guide Page', content: WP03B1_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    await t.editor.click();
    await page.keyboard.press('Control+Home');
    const outline = t.dialog.getByRole('menu', { name: 'Go to heading' });
    const entries = outline.getByRole('menuitem');
    const status = t.dialog.locator('.notes-cm-status');

    // The controls: at the toolbar's end beside Find, apart from formatting;
    // Go to heading claims no shortcut and opens a menu; the toolbar keeps to
    // one row on the desktop.
    expect(await t.toolbar.getByRole('group', { name: 'History, navigation and search' }).getByRole('button').evaluateAll((buttons) => buttons
      .filter((button) => !button.closest('[role="menu"]'))
      .map((button) => [button.getAttribute('aria-label'), button.dataset.tooltip, button.getAttribute('aria-keyshortcuts'), button.getAttribute('aria-haspopup')]))).toEqual([
      ['Undo', 'Undo (Ctrl+Z)', 'Control+Z', null],
      ['Redo', 'Redo (Ctrl+Y)', 'Control+Y', null],
      ['Go to heading', 'Go to heading', null, 'menu'],
      ['Go to line', 'Go to line (Ctrl+Alt+G)', 'Control+Alt+G', null],
      ['Find and replace', 'Find and replace (Ctrl+F)', 'Control+F', null],
    ]);
    expect(await t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => new Set(buttons
      .map((button) => Math.round(button.getBoundingClientRect().top))).size)).toBe(1);

    // The inventory: the parse's headings, in order, levels shown; code is not listed.
    await t.tool('Go to heading').click();
    await expect(outline).toBeVisible();
    const listed = [
      ['1', 'Field guide', 'H1 · 1'],
      ['2', 'Notes', 'H2 · 6'],
      ['2', 'Setext section', 'H2 · 38'],
      ['3', 'Deep dive', 'H2 · 41'.replace('H2', 'H3')],
      ['2', 'Notes', 'H2 · 68'],
      ['4', 'Fourth level', 'H4 · 70'],
      ['5', 'Fifth level', 'H5 · 71'],
      ['6', 'Sixth level with a very long title that keeps going well past the width of any menu on a phone', 'H6 · 72'],
      ['2', 'Notes', 'H2 · 99'],
    ];
    expect(await outlineEntries(t)).toEqual(listed);
    expect(listed).toHaveLength((renderMarkdown(WP03B1_NOTE).match(/<h[1-6]>/g) || []).length);
    await expect(entries.first()).toHaveAccessibleName('Field guide, heading 1, line 1');
    await expect(entries.nth(1)).toHaveAccessibleName('Notes, heading 2, line 6');
    // The caret's own section is marked; the menu opens on it.
    await expect(entries.first()).toHaveAttribute('aria-current', 'location');
    await expect(entries.first()).toBeFocused();
    // Levels are indented; the long heading is cut short within the menu.
    const geometry = await outline.evaluate((menu) => {
      const items = [...menu.querySelectorAll('.notes-cm-outline-item')];
      const box = menu.getBoundingClientRect();
      return {
        starts: items.map((entry) => Math.round(entry.querySelector('.notes-cm-outline-label').getBoundingClientRect().left
          + parseFloat(getComputedStyle(entry.querySelector('.notes-cm-outline-label')).paddingLeft))),
        longCut: (() => { const label = items[7].querySelector('.notes-cm-outline-label'); return label.scrollWidth > label.clientWidth; })(),
        inside: items.every((entry) => entry.getBoundingClientRect().right <= box.right + 0.5),
        viewport: document.documentElement.clientWidth,
        right: box.right,
      };
    });
    expect(geometry.starts[1]).toBeGreaterThan(geometry.starts[0]);
    expect(geometry.starts[3]).toBeGreaterThan(geometry.starts[1]);
    expect(geometry.starts[7]).toBeGreaterThan(geometry.starts[6]);
    expect(geometry).toMatchObject({ longCut: true, inside: true });
    expect(geometry.right).toBeLessThanOrEqual(geometry.viewport);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'go-to-heading-desktop.png') });

    // Choosing the second `Notes` goes to that one, scrolled into view near
    // the top, focus back in the source; nothing changes, nothing recorded.
    const second = WP03B1_NOTE.indexOf('## Notes', WP03B1_NOTE.indexOf('## Notes') + 1) + 3;
    await entries.nth(4).click();
    await expect(outline).toBeHidden();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: second, line: 68, ranges: 1, visible: true, focused: true });
    expect((await caretFacts(page)).fromTop).toBeLessThan(60);
    await expect(t.editor).toBeFocused();
    expect(await t.markdown()).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'go-to-heading-arrived.png') });
    // The third `Notes`, at the very end, and the first heading, at the very start.
    await t.tool('Go to heading').click();
    await expect(entries.nth(4)).toHaveAttribute('aria-current', 'location');
    await expect(entries.nth(4)).toBeFocused();
    await entries.nth(8).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: WP03B1_NOTE.lastIndexOf('## Notes') + 3, line: 99, visible: true });
    await t.tool('Go to heading').click();
    await entries.first().click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 2, line: 1, visible: true });

    // Keyboard: the trigger opens on the first or last entry; arrows, Home,
    // End and Enter choose; Escape closes only the menu.
    await t.tool('Go to heading').focus();
    await page.keyboard.press('ArrowUp');
    await expect(entries.last()).toBeFocused();
    await page.keyboard.press('Home');
    await expect(entries.first()).toBeFocused();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await expect(entries.nth(2)).toBeFocused();
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: WP03B1_NOTE.indexOf('Setext section'), line: 38, visible: true, focused: true });
    await t.tool('Go to heading').focus();
    await page.keyboard.press('ArrowDown');
    await expect(outline).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(outline).toBeHidden();
    await expect(t.tool('Go to heading')).toBeFocused();
    await expect(t.dialog).toBeVisible();
    expect(await t.markdown()).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // In a dirty draft: navigation keeps the draft and its unsaved state, and
    // Undo still takes back the typing in one step.
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type(' draft');
    const draft = `${WP03B1_NOTE} draft`;
    await expect.poll(t.markdown).toBe(draft);
    expect(await dirtyNow(t)).toBe(true);
    await t.tool('Go to heading').click();
    await entries.nth(1).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 6, visible: true });
    expect(await t.markdown()).toBe(draft);
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();

    // Live: the list is read again on every opening, from the source as it is.
    const goTo = async (index) => {
      await t.tool('Go to heading').click();
      await entries.nth(index).click();
      await expect(t.editor).toBeFocused();
    };
    const lines = () => outlineEntries(t).then((list) => list.map(([level, text, hint]) => `${level}:${text}@${hint.split(' · ')[1]}`));
    // Adding a heading (typed), then going to it.
    await selectSource(page, [[0, 0]]);
    await page.keyboard.press('End');
    await page.keyboard.type('\n\n### Added here');
    await t.tool('Go to heading').click();
    expect((await lines()).slice(0, 3)).toEqual(['1:Field guide@1', '3:Added here@3', '2:Notes@8']);
    await entries.nth(1).click();
    let now = await t.markdown();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: at(now, 'Added here'), line: 3 });
    // Changing its level from the Heading menu.
    await t.tool('Heading').click();
    await t.dialog.getByRole('menu', { name: 'Heading' }).getByRole('menuitem', { name: 'Heading 5', exact: true }).click();
    await t.tool('Go to heading').click();
    expect((await lines())[1]).toBe('5:Added here@3');
    await page.keyboard.press('Escape');
    // Renaming it.
    now = await t.markdown();
    await selectSource(page, [[at(now, 'here'), at(now, 'here') + 4]]);
    await page.keyboard.type('there');
    await t.tool('Go to heading').click();
    expect((await lines())[1]).toBe('5:Added there@3');
    await page.keyboard.press('Escape');
    // Undo and Redo.
    await t.editor.focus();
    await page.keyboard.press('Control+z');
    await t.tool('Go to heading').click();
    expect((await lines())[1]).toBe('5:Added here@3');
    await page.keyboard.press('Escape');
    await t.editor.focus();
    await page.keyboard.press('Control+y');
    await t.tool('Go to heading').click();
    expect((await lines())[1]).toBe('5:Added there@3');
    await page.keyboard.press('Escape');
    // Moving the heading's line down (CodeMirror's Alt+ArrowDown), then going to it.
    now = await t.markdown();
    await selectSource(page, [[at(now, 'there'), at(now, 'there')]]);
    await page.keyboard.press('Alt+ArrowDown');
    now = await t.markdown();
    await t.tool('Go to heading').click();
    expect((await lines())[1]).toBe('5:Added there@4');
    await entries.nth(1).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: at(now, 'Added there'), line: 4 });
    // Removing it (Paragraph).
    await t.tool('Heading').click();
    await t.dialog.getByRole('menu', { name: 'Heading' }).getByRole('menuitem', { name: 'Paragraph', exact: true }).click();
    await t.tool('Go to heading').click();
    expect((await lines()).slice(0, 2)).toEqual(['1:Field guide@1', '2:Notes@8']);
    await page.keyboard.press('Escape');
    // Replacing the whole source: only its headings, at their own positions.
    const replaced = 'Lead\n\n## Only\n\n```\n# fenced\n```\n\n## Only';
    await replaceSource(page, replaced);
    await t.tool('Go to heading').click();
    expect(await lines()).toEqual(['2:Only@3', '2:Only@9']);
    await entries.nth(1).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: replaced.lastIndexOf('Only'), line: 9 });
    expect(await t.markdown()).toBe(replaced);

    // No headings: a clear note, Escape still closes, focus back on the trigger.
    await replaceSource(page, 'Just text.\n\n```\n# fenced only\n```');
    await t.tool('Go to heading').click();
    await expect(outline).toBeVisible();
    await expect(entries).toHaveCount(0);
    await expect(outline.locator('.notes-cm-menu-note')).toHaveText('No headings in this note.');
    await expect(outline).toHaveAccessibleDescription('No headings in this note.');
    await expect(outline).toBeFocused();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'go-to-heading-empty.png') });
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Escape');
    await expect(outline).toBeHidden();
    await expect(t.tool('Go to heading')).toBeFocused();
    await expect(t.dialog).toBeVisible();
    // Raw HTML: what follows it is not listed, and the menu says so.
    await replaceSource(page, '# Kept\n\n<div>\n\n## After html');
    await t.tool('Go to heading').click();
    expect(await lines()).toEqual(['1:Kept@1']);
    await expect(outline.locator('.notes-cm-menu-note')).toHaveText('Headings after raw HTML are not listed.');
    await page.keyboard.press('Escape');
    await expect(status).toHaveText('');

    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1: Go to line is CodeMirror’s own panel: valid, invalid, empty and out-of-range lines, Escape, focus, and Find beside it', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Line Page', content: WP03B1_NOTE, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    await page.keyboard.press('Control+Home');
    const panel = t.dialog.locator('.cm-panel.cm-goto-line');
    const field = panel.locator('input[name="line"]');
    const status = t.dialog.locator('.notes-cm-status');
    const total = WP03B1_NOTE.split('\n').length;
    const lineStart = (number) => WP03B1_NOTE.split('\n').slice(0, number - 1).reduce((sum, line) => sum + line.length + 1, 0);
    const fieldFocused = () => t.dialog.locator('#content-editor').evaluate((host) => host.shadowRoot.activeElement?.getAttribute('name') ?? null);

    // The toolbar control opens CodeMirror's panel on the caret's line, its field focused.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await expect(field).toHaveValue('1');
    await expect.poll(fieldFocused).toBe('line');
    await expect(panel.getByRole('button', { name: 'Go' })).toBeVisible();
    await field.fill('42');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'go-to-line-desktop.png') });
    await page.keyboard.press('Enter');
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStart(42), line: 42, column: 0, visible: true, focused: true });
    await expect(t.editor).toBeFocused();
    expect(await t.markdown()).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await expect(status).toHaveText('');

    // Its key, Ctrl+Alt+G, from the source; a column after `:`.
    await page.keyboard.press('Control+Alt+g');
    await expect(panel).toBeVisible();
    await expect(field).toHaveValue('42');
    await field.fill('10:5');
    await panel.getByRole('button', { name: 'Go' }).click();
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStart(10) + 5, line: 10, column: 5, focused: true });

    // Unreadable or empty: the panel stays, the field is marked invalid, and
    // the status says what it takes; nothing moves or changes.
    for (const entry of ['abc', '', '   ', '1.5']) {
      await page.keyboard.press('Control+Alt+g');
      await expect(panel).toBeVisible();
      await field.fill(entry);
      await page.keyboard.press('Enter');
      await expect(panel, entry).toBeVisible();
      await expect(field).toHaveAttribute('aria-invalid', 'true');
      await expect(status).toHaveText(`Enter a line number from 1 to ${total}, such as 12 or 12:4.`);
      await expect.poll(() => caretFacts(page)).toMatchObject({ line: 10, column: 5 });
      await page.keyboard.press('Escape');
      await expect(panel).toHaveCount(0);
      await expect(t.editor).toBeFocused();
    }
    await page.keyboard.press('Control+Alt+g');
    await field.fill('xyz');
    await page.keyboard.press('Enter');
    await expect(field).toHaveAttribute('aria-invalid', 'true');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1_SHOTS, 'go-to-line-invalid.png') });
    // Typing again clears the mark.
    await field.fill('3');
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 3, column: 0 });

    // Past the end: the last line, as CodeMirror does, and the status says so.
    await page.keyboard.press('Control+Alt+g');
    await field.fill('999');
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStart(total), line: total, visible: true, focused: true });
    await expect(status).toHaveText(`There is no line 999; the note has ${total} lines. Moved to line ${total}.`);
    // Line 0: the first line.
    await page.keyboard.press('Control+Alt+g');
    await field.fill('0');
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1, visible: true });

    // Escape closes only the panel: the dialog stays, the caret stays, focus
    // returns to the source. The × does the same.
    await page.keyboard.press('Control+Alt+g');
    await field.fill('50');
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeFocused();
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 1 });
    await t.tool('Go to line').click();
    await panel.locator('.cm-dialog-close').click();
    await expect(panel).toHaveCount(0);
    await expect(t.editor).toBeFocused();
    await expect(t.dialog).toBeVisible();
    // With a toolbar tooltip showing, Escape still belongs to the panel.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await t.tool('Bold').hover();
    await expect.poll(async () => (await tooltipFacts(t.tool('Bold'))).opacity).toBe('1');
    await field.focus();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeFocused();
    await page.mouse.move(0, 0);

    // Beside Find and replace: each panel keeps its own Escape.
    await page.keyboard.press('Control+f');
    const search = t.dialog.locator('.cm-panel.cm-search');
    await expect(search).toBeVisible();
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await expect(search).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(search).toBeVisible();
    await search.locator('input[name="search"]').focus();
    await page.keyboard.press('Escape');
    await expect(search).toHaveCount(0);
    await expect(t.dialog).toBeVisible();
    // And beside the Heading menu and the help: opening a menu leaves the panel be.
    await t.tool('Go to line').click();
    await t.tool('Heading').click();
    await expect(t.dialog.getByRole('menu', { name: 'Heading' })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(panel).toBeVisible();
    await field.focus();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(t.dialog).toBeVisible();

    // A dirty draft stays dirty and keeps its one-step Undo.
    await page.keyboard.press('Control+End');
    await page.keyboard.type('!');
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+Alt+g');
    await field.fill('5');
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 5 });
    expect(await t.markdown()).toBe(`${WP03B1_NOTE}!`);
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // The existing shortcuts still format.
    await freshSource(page, t, 'a word', 4);
    await page.keyboard.press('Control+b');
    await expect.poll(t.markdown).toBe('a **word**');
    await page.keyboard.press('Control+z');

    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1: at desktop, 390px, 320px and short viewports the toolbar, menus and Go to line panel stay usable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Layout Page', content: WP03B1_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
    const outline = t.dialog.getByRole('menu', { name: 'Go to heading' });
    const panel = t.dialog.locator('.cm-panel.cm-goto-line');
    // Every option of a menu can be reached: in view horizontally, and
    // scrolled to within the menu (which itself stays in the viewport's width).
    const reachable = (menu) => menu.evaluate((node) => {
      const box = node.getBoundingClientRect();
      const page = document.documentElement;
      const items = [...node.querySelectorAll('[role="menuitem"]')];
      const out = items.filter((entry) => {
        entry.scrollIntoView({ block: 'nearest' });
        const b = entry.getBoundingClientRect();
        const m = node.getBoundingClientRect();
        return b.width === 0 || b.left < m.left - 0.5 || b.right > m.right + 0.5 || b.top < m.top - 0.5 || b.bottom > m.bottom + 0.5
          || b.top < 0 || b.bottom > page.clientHeight + 0.5;
      }).length;
      node.scrollTop = 0;
      return { items: items.length, out, left: box.left, right: box.right, width: page.clientWidth };
    });
    const toolbarFits = () => t.toolbar.evaluate((toolbar) => {
      const box = toolbar.getBoundingClientRect();
      return [...toolbar.querySelectorAll('.notes-cm-button')].filter((button) => {
        const b = button.getBoundingClientRect();
        return b.width === 0 || b.left < box.left - 0.5 || b.right > box.right + 0.5 || b.bottom > box.bottom + 0.5;
      }).length;
    });
    for (const [name, viewport] of [
      ['desktop', { width: 1280, height: 800 }],
      ['390', { width: 390, height: 760 }],
      ['320', { width: 320, height: 640 }],
      ['short', { width: 1024, height: 420 }],
    ]) {
      await page.setViewportSize(viewport);
      await t.editor.click();
      expect(await toolbarFits(), name).toBe(0);
      // The Heading menu: all seven options.
      await t.tool('Heading').scrollIntoViewIfNeeded();
      await t.tool('Heading').click();
      await expect(headingMenu).toBeVisible();
      const levels = await reachable(headingMenu);
      expect(levels, name).toMatchObject({ items: 7, out: 0 });
      expect(levels.left, name).toBeGreaterThanOrEqual(0);
      expect(levels.right, name).toBeLessThanOrEqual(levels.width);
      await page.keyboard.press('End');
      await expect(headingMenu.getByRole('menuitem', { name: 'Paragraph' })).toBeFocused();
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B1_SHOTS, `layout-heading-menu-${name}.png`) });
      await page.keyboard.press('Escape');
      // Go to heading: all nine headings, the long one cut short in the menu.
      await t.tool('Go to heading').scrollIntoViewIfNeeded();
      await t.tool('Go to heading').click();
      await expect(outline).toBeVisible();
      const listed = await reachable(outline);
      expect(listed, name).toMatchObject({ items: 9, out: 0 });
      expect(listed.left, name).toBeGreaterThanOrEqual(0);
      expect(listed.right, name).toBeLessThanOrEqual(listed.width);
      await page.keyboard.press('End');
      await expect(outline.getByRole('menuitem').last()).toBeFocused();
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B1_SHOTS, `layout-go-to-heading-${name}.png`) });
      await page.keyboard.press('Enter');
      await expect.poll(() => caretFacts(page), name).toMatchObject({ line: 99, visible: true, focused: true });
      // Go to line: the panel and its controls fit the source's width.
      await t.tool('Go to line').scrollIntoViewIfNeeded();
      await t.tool('Go to line').click();
      await expect(panel).toBeVisible();
      const fits = await panel.evaluate((node) => {
        const box = node.getBoundingClientRect();
        return [...node.querySelectorAll('input, button')].every((control) => {
          const b = control.getBoundingClientRect();
          return b.width > 0 && b.left >= box.left - 0.5 && b.right <= box.right + 0.5;
        }) && box.right <= document.documentElement.clientWidth + 0.5;
      });
      expect(fits, name).toBe(true);
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B1_SHOTS, `layout-go-to-line-${name}.png`) });
      await panel.locator('input[name="line"]').fill('6');
      await page.keyboard.press('Enter');
      await expect.poll(() => caretFacts(page), name).toMatchObject({ line: 6, visible: true, focused: true });
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    expect(await t.markdown()).toBe(WP03B1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-1-F1: Go to heading never calls an incomplete inventory empty, and Go
// to Line's panel owns its Escape, reads the current source, survives a reset
// or teardown, keeps its feedback to itself and comes into view when opened.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP03B1F1_SHOTS = process.env.NOTES_WP03B1F1_SHOTS
  ? path.resolve(process.env.NOTES_WP03B1F1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-1-f1/', import.meta.url));
const TWENTY = Array.from({ length: 20 }, (_, i) => `Row ${i + 1} text`).join('\n');
const lineStartIn = (text, number) => text.split('\n').slice(0, number - 1).reduce((sum, line) => sum + line.length + 1, 0);
const gotoParts = (t) => {
  const panel = t.dialog.locator('.cm-panel.cm-goto-line');
  return {
    panel,
    field: panel.locator('input[name="line"]'),
    go: panel.getByRole('button', { name: 'Go' }),
    closeButton: panel.locator('.cm-dialog-close'),
    status: t.dialog.locator('.notes-cm-status'),
  };
};
const shadowActive = (t) => t.dialog.locator('#content-editor').evaluate((host) => {
  const active = host.shadowRoot.activeElement;
  if (!active) return null;
  if (active.classList.contains('cm-content')) return 'source';
  if (active.classList.contains('cm-dialog-close')) return 'close';
  return active.getAttribute('name') || active.textContent;
});
const caretAtLine = (page, number) => page.evaluate((n) => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const at = view.state.doc.line(n).from;
  view.dispatch({ selection: { anchor: at } });
}, number);

test('WP03B-1-F1 A: Go to heading says when raw HTML leaves its list incomplete, never that the note has none', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1F1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const reported = '<div>\n# Real title\n</div>';
    // CreatorCrate's renderer shows the heading the parse keeps inside HTML.
    expect(renderMarkdown(reported)).toContain('<h1>Real title</h1>');
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Html Page', content: reported, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const outline = t.dialog.getByRole('menu', { name: 'Go to heading' });
    const entries = outline.getByRole('menuitem');
    const noteText = outline.locator('.notes-cm-menu-note');
    const INCOMPLETE_EMPTY = 'No headings can be listed: from raw HTML on, where its Markdown ends is uncertain.';
    const INCOMPLETE = 'Headings after raw HTML are not listed.';
    const show = async (source) => {
      if (source !== null) await replaceSource(page, source);
      await t.tool('Go to heading').click();
      await expect(outline).toBeVisible();
    };

    // D, the reported note: incomplete, nothing safe to list.
    await show(null);
    await expect(entries).toHaveCount(0);
    await expect(noteText).toHaveText(INCOMPLETE_EMPTY);
    await expect(outline).toHaveAccessibleDescription(INCOMPLETE_EMPTY);
    await expect(outline).toBeFocused();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1F1_SHOTS, 'go-to-heading-incomplete-empty.png') });
    await page.keyboard.press('Escape');
    await expect(outline).toBeHidden();

    // B: an ordinary note with no headings is complete and empty.
    await show('Just text.\n\nMore text.');
    await expect(entries).toHaveCount(0);
    await expect(noteText).toHaveText('No headings in this note.');
    await page.keyboard.press('Escape');

    // A: an ordinary note with headings: listed, no note.
    await show('# One\n\ntext\n\n## Two');
    await expect(entries).toHaveCount(2);
    await expect(noteText).toBeHidden();
    await page.keyboard.press('Escape');

    // C: a safe heading before a separated HTML-like region without heading
    // nodes: listed, the menu saying the rest is not, and it still navigates.
    const safe = '# Safe heading\n\ntext\n\n<section>\nplain words\n</section>\n\nafter';
    await show(safe);
    await expect(entries).toHaveCount(1);
    await expect(noteText).toHaveText(INCOMPLETE);
    await expect(outline).toHaveAccessibleDescription(INCOMPLETE);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B1F1_SHOTS, 'go-to-heading-incomplete-safe.png') });
    await entries.first().click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: safe.indexOf('Safe heading'), line: 1, focused: true });
    expect(await t.markdown()).toBe(safe);

    // D: an HTML-like region with no recognized heading nodes.
    await show('<p>\nplain\n</p>');
    await expect(entries).toHaveCount(0);
    await expect(noteText).toHaveText(INCOMPLETE_EMPTY);
    await page.keyboard.press('Escape');

    // D: an HTML-like region followed by recognized headings.
    await show('<br>\n\n# After\n\n## After two');
    await expect(entries).toHaveCount(0);
    await expect(noteText).toHaveText(INCOMPLETE_EMPTY);
    await page.keyboard.press('Escape');

    // E, a parse not yet finished, is not forced here (WP03B-1-F2): CPU
    // throttling and an oversized note made that interval depend on the
    // host and on background parsing. Its inventory (null, then the safe
    // headings) is gated by the deterministic test in
    // notes-editor-codemirror-parse.test.js ('WP03B-1: an unavailable parse
    // lists no headings'); the stable states are all checked above.

    expect(await dirtyNow(t)).toBe(true);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F1 B: Escape from the Go to line field, Go or × closes only the panel, clean or dirty', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Escape Page', content: TWENTY, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const { panel, field, closeButton } = gotoParts(t);
    const cdp = await page.context().newCDPSession(page);

    for (const dirty of [true, false]) {
      await t.editor.click();
      if (dirty) {
        await page.keyboard.press('Control+End');
        await page.keyboard.type(' edited');
      }
      const draft = await t.markdown();
      expect(await dirtyNow(t)).toBe(dirty);
      // From the field, from Go (one Tab) and from × (two Tabs).
      for (const [where, tabs] of [['line', 0], ['Go', 1], ['close', 2]]) {
        await t.tool('Go to line').click();
        await expect(panel).toBeVisible();
        for (let i = 0; i < tabs; i += 1) await page.keyboard.press('Tab');
        expect(await shadowActive(t), where).toBe(where);
        await page.keyboard.press('Escape');
        await expect(panel, where).toHaveCount(0);
        await expect(t.dialog, where).toBeVisible();
        await expect(t.confirmation, where).toBeHidden();
        await expect(t.editor, where).toBeFocused();
        expect(await t.markdown(), where).toBe(draft);
        expect(await dirtyNow(t), where).toBe(dirty);
      }
      // × through Enter and Space closes it too, focus back in the source.
      for (const key of ['Enter', ' ']) {
        await t.tool('Go to line').click();
        await closeButton.focus();
        await page.keyboard.press(key);
        await expect(panel, key).toHaveCount(0);
        await expect(t.editor, key).toBeFocused();
        await expect(t.confirmation).toBeHidden();
        expect(await t.markdown()).toBe(draft);
      }
      // A composition's Escape in the field is the composition's: the panel,
      // the dialog and the draft stay; once it ends, Escape closes the panel.
      await t.tool('Go to line').click();
      await field.fill('');
      await cdp.send('Input.imeSetComposition', { text: 'に', selectionStart: 1, selectionEnd: 1 });
      await page.keyboard.press('Escape');
      await page.waitForTimeout(200);
      await expect(panel).toBeVisible();
      await expect(t.dialog).toBeVisible();
      await expect(t.confirmation).toBeHidden();
      await cdp.send('Input.imeSetComposition', { text: '', selectionStart: 0, selectionEnd: 0 });
      await page.keyboard.press('Escape');
      await expect(panel).toHaveCount(0);
      await expect(t.editor).toBeFocused();
      await expect(t.dialog).toBeVisible();
      expect(await t.markdown()).toBe(draft);
      // With the panel closed, Escape is the dialog's again (the pointer, off
      // the toolbar, leaves no tooltip for it to dismiss first).
      await page.mouse.move(0, 0);
      await expect.poll(() => visibleTips(t)).toEqual([]);
      await page.keyboard.press('Escape');
      if (dirty) {
        await expect(t.confirmation).toBeVisible();
        await t.confirmation.getByRole('button', { name: 'Cancel' }).click();
        await expect(t.dialog).toBeVisible();
        expect(await t.markdown()).toBe(draft);
        // Back to clean for the next round.
        await replaceSource(page, TWENTY);
        expect(await dirtyNow(t)).toBe(false);
      } else {
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
      }
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F1 C: Go to line reads the source as it is when Go is pressed, never the one it opened on', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Relative Page', content: TWENTY, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const { panel, field, status } = gotoParts(t);
    const submit = async (entry) => {
      await field.fill(entry);
      await field.press('Enter');
      await expect(panel).toHaveCount(0);
    };

    // C1, as reported: caret on line 2, the panel opened, line 18 clicked, `+5`.
    await t.editor.click();
    await caretAtLine(page, 2);
    await t.tool('Go to line').click();
    await expect(field).toHaveValue('2');
    await t.editor.locator('.cm-line').nth(17).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 18 });
    await expect(panel).toBeVisible();
    await submit('+5');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(TWENTY, 20), line: 20, column: 0, visible: true, focused: true });
    await expect(status).toHaveText('There is no line 23; the note has 20 lines. Moved to line 20.');
    expect(await t.markdown()).toBe(TWENTY);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();

    // Negative and absolute entries after the caret moved under the open panel.
    await t.tool('Go to line').click();
    await caretAtLine(page, 18);
    await submit('-4');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 14, visible: true });
    await expect(status).toHaveText('');
    await t.tool('Go to line').click();
    await caretAtLine(page, 3);
    await submit('9');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 9, column: 0 });
    // Line and column, within and past the line's end.
    await t.tool('Go to line').click();
    await submit('2:3');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(TWENTY, 2) + 3, line: 2, column: 3 });
    await t.tool('Go to line').click();
    await submit('2:999');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(TWENTY, 2) + 'Row 2 text'.length, line: 2 });

    // Percentage after the document changed under the open panel.
    const forty = Array.from({ length: 40 }, (_, i) => `Forty ${i + 1}`).join('\n');
    await t.tool('Go to line').click();
    await replaceSource(page, forty);
    await expect(panel).toBeVisible();
    await submit('50%');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(forty, 20), line: 20, visible: true });
    expect(await t.markdown()).toBe(forty);

    // C2, as reported: shortened to `one` under the open panel, then `20`.
    await t.tool('Go to line').click();
    await replaceSource(page, 'one');
    await submit('20');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1, focused: true });
    await expect(status).toHaveText('There is no line 20; the note has 1 line. Moved to line 1.');
    expect(await t.markdown()).toBe('one');

    // Expanded under the open panel.
    const sixty = Array.from({ length: 60 }, (_, i) => `Sixty ${i + 1}`).join('\n');
    await t.tool('Go to line').click();
    await replaceSource(page, sixty);
    await submit('55:2');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(sixty, 55) + 2, line: 55, visible: true });
    expect(await t.markdown()).toBe(sixty);

    // Undo and Redo changing the length under the open panel.
    await replaceSource(page, TWENTY);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await page.keyboard.insertText('\nExtra 21\nExtra 22\nExtra 23');
    const grown = `${TWENTY}\nExtra 21\nExtra 22\nExtra 23`;
    expect(await t.markdown()).toBe(grown);
    await t.tool('Go to line').click();
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(TWENTY);
    await field.focus();
    await submit('23');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(TWENTY, 20), line: 20 });
    await t.tool('Go to line').click();
    await t.tool('Redo').click();
    await expect.poll(t.markdown).toBe(grown);
    await field.focus();
    await submit('23');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(grown, 23), line: 23 });
    // Navigation added no history: Undo takes back the typed lines in one step.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(TWENTY);

    // Single-line and empty documents.
    await replaceSource(page, 'only line');
    await t.tool('Go to line').click();
    await submit('+3');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1 });
    await t.tool('Go to line').click();
    await submit('1:4');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 4, line: 1, column: 4 });
    await replaceSource(page, '');
    await t.tool('Go to line').click();
    await submit('7');
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1 });
    expect(await t.markdown()).toBe('');
    // An unreadable entry still keeps the panel open; nothing moves.
    await t.tool('Go to line').click();
    await field.fill('nope');
    await field.press('Enter');
    await expect(panel).toBeVisible();
    await expect(field).toHaveAttribute('aria-invalid', 'true');
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);

    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F1 D: a reset, Discard, close or replacement with Go to line open leaves no error, panel or stale work', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Reset Page', content: TWENTY, projectIds: [t.project.id] });
    await t.visit();
    const { panel, field } = gotoParts(t);
    const reset = (value) => t.dialog.locator('#note-form').evaluate((form, text) => form.__creatorCrateNotesEditor.resetMarkdown(text), value);
    // Deferred work (microtasks, frames and timers) has had its turn.
    const settle = () => page.waitForTimeout(150);
    await t.open(note);
    await t.editor.click();

    // In-place reset with the panel open, focus in it, repeated: no error,
    // no panel, focus back in the source, and Go to line opens again.
    for (let round = 0; round < 3; round += 1) {
      await t.tool('Go to line').click();
      await expect(panel).toBeVisible();
      await field.fill('7');
      const value = `Reset ${round}\n${TWENTY}`;
      await reset(value);
      await settle();
      await expect(panel).toHaveCount(0);
      expect(await t.markdown()).toBe(value);
      await expect(t.editor).toBeFocused();
      await expect(t.tool('Undo')).toBeDisabled();
      await page.keyboard.press('Control+Alt+g');
      await expect(panel).toBeVisible();
      await field.fill('4');
      await field.press('Enter');
      await expect(panel).toHaveCount(0);
      await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(value, 4), line: 4, focused: true });
      expect(await t.markdown()).toBe(value);
    }
    // A reset with the panel open but focus in the source keeps focus there.
    await t.tool('Go to line').click();
    await t.editor.focus();
    await reset(TWENTY);
    await settle();
    await expect(panel).toHaveCount(0);
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(false);

    // Confirmed Discard with the panel open (dirty).
    await page.keyboard.press('Control+End');
    await page.keyboard.type(' draft');
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    // Past the host's delayed editor release.
    await page.waitForTimeout(1500);

    // Dialog close with the panel open (clean), then the delayed release.
    await t.open(note);
    expect(await t.markdown()).toBe(TWENTY);
    await t.editor.click();
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await page.waitForTimeout(1500);

    // Replacement: close with the panel open and open another note's editor
    // inside the release delay; the new editor's panel works normally.
    await t.open(note);
    await t.editor.click();
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.open(t.beta);
    await expect(t.editor).toContainText('Beta body');
    await page.waitForTimeout(1500);
    await t.editor.click();
    await expect(panel).toHaveCount(0);
    await t.tool('Go to line').click();
    await expect(panel).toHaveCount(1);
    await field.fill('1:2');
    await field.press('Enter');
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 2, line: 1, focused: true });
    expect(await t.markdown()).toBe('Beta body');
    // Repeated open, close and reset in the new editor.
    for (let round = 0; round < 3; round += 1) {
      await page.keyboard.press('Control+Alt+g');
      await expect(panel).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(panel).toHaveCount(0);
      await page.keyboard.press('Control+Alt+g');
      await reset('Beta body');
      await settle();
      await expect(panel).toHaveCount(0);
      await expect(t.editor).toBeFocused();
    }
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await page.waitForTimeout(1500);

    expect(t.saved(note).content).toBe(TWENTY);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F1 E: Go to line’s invalid-entry message lasts only as long as the entry and the panel', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Feedback Page', content: TWENTY, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    await t.editor.click();
    const { panel, field, closeButton, status } = gotoParts(t);
    const INVALID = 'Enter a line number from 1 to 20, such as 12 or 12:4.';
    const invalid = async (message = INVALID) => {
      await t.tool('Go to line').click();
      await field.fill('oops');
      await field.press('Enter');
      await expect(panel).toBeVisible();
      await expect(field).toHaveAttribute('aria-invalid', 'true');
      await expect(status).toHaveText(message);
    };
    // Corrected entry: both marks go as it changes; Escape; reopened clean.
    await invalid();
    await field.fill('5');
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await expect(status).toHaveText('');
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await t.tool('Go to line').click();
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await expect(status).toHaveText('');
    await page.keyboard.press('Escape');
    // Escape with the invalid entry still there.
    await invalid();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(status).toHaveText('');
    // × with it.
    await invalid();
    await closeButton.click();
    await expect(panel).toHaveCount(0);
    await expect(status).toHaveText('');
    // A successful entry after it.
    await invalid();
    await field.fill('6');
    await field.press('Enter');
    await expect(panel).toHaveCount(0);
    await expect(status).toHaveText('');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 6 });
    // Reopened after each: nothing stale.
    await t.tool('Go to line').click();
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await expect(status).toHaveText('');
    await page.keyboard.press('Escape');

    // Another operation's message, said while the panel is open, outlives it.
    const html = '<div>\n\ntext';
    await replaceSource(page, html);
    await page.keyboard.press('Control+End');
    await invalid('Enter a line number from 1 to 3, such as 12 or 12:4.');
    await t.tool('Horizontal rule').click();
    const declined = await status.textContent();
    expect(declined).not.toBe('');
    expect(declined).not.toContain('Enter a line number');
    await field.focus();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(status).toHaveText(declined);
    expect(await t.markdown()).toBe(html);

    // A reset, and a replaced editor, show none of it.
    await invalid('Enter a line number from 1 to 3, such as 12 or 12:4.');
    await t.dialog.locator('#note-form').evaluate((form, text) => form.__creatorCrateNotesEditor.resetMarkdown(text), TWENTY);
    await expect(panel).toHaveCount(0);
    await expect(status).toHaveText('');
    await t.tool('Go to line').click();
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await field.fill('oops');
    await field.press('Enter');
    await expect(status).toHaveText(INVALID);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    await t.editor.click();
    await expect(status).toHaveText('');
    await t.tool('Go to line').click();
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    await page.keyboard.press('Escape');

    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F1 F: Go to line opened by keyboard, pointer or shortcut is scrolled into view, at every size', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1F1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Reveal Page', content: WP03B1_NOTE, projectIds: [t.project.id] });
    await t.visit();
    const { panel, field } = gotoParts(t);
    // Each control inside the dialog's scrolling body, the viewport and every
    // clipping ancestor, and the topmost element at its centre.
    const controlsShown = () => panel.evaluate((node) => {
      const clipped = (control) => {
        const b = control.getBoundingClientRect();
        if (b.width === 0 || b.height === 0) return 'empty';
        if (b.top < -0.5 || b.bottom > window.innerHeight + 0.5 || b.left < -0.5 || b.right > window.innerWidth + 0.5) return 'viewport';
        for (let at = control.parentElement || control.getRootNode().host; at; at = at.parentElement || at.getRootNode().host) {
          const { overflowX, overflowY } = getComputedStyle(at);
          if (overflowX === 'visible' && overflowY === 'visible') continue;
          const c = at.getBoundingClientRect();
          if (b.top < c.top - 0.5 || b.bottom > c.bottom + 0.5 || b.left < c.left - 0.5 || b.right > c.right + 0.5) return at.className || at.tagName;
        }
        const root = control.getRootNode();
        const hit = root.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2);
        return hit === control || control.contains(hit) ? null : `covered by ${hit?.className || hit?.tagName}`;
      };
      return [...node.querySelectorAll('input, button')].map(clipped);
    });
    const regionTop = () => t.dialog.evaluate((dialog) => {
      const scrolling = [...dialog.querySelectorAll('*')].find((node) => {
        const { overflowY } = getComputedStyle(node);
        return (overflowY === 'auto' || overflowY === 'scroll') && node.scrollHeight > node.clientHeight + 1 && node.contains(document.querySelector('#content-editor'));
      });
      return scrolling ? Math.round(scrolling.scrollTop) : null;
    });
    const shown = async (name) => {
      await expect(panel, name).toBeVisible();
      await expect.poll(controlsShown, { message: name }).toEqual([null, null, null]);
      await expect.poll(() => shadowActive(t), { message: name }).toBe('line');
    };
    const close = async () => {
      await page.keyboard.press('Escape');
      await expect(panel).toHaveCount(0);
    };

    // The reported case: 1024×420, the toolbar's Go to line focused, Enter.
    await page.setViewportSize({ width: 1024, height: 420 });
    await t.open(note);
    await t.editor.click();
    await page.keyboard.press('Control+Home');
    await t.tool('Go to line').focus();
    await page.keyboard.press('Enter');
    await shown('short keyboard');
    await page.mouse.move(0, 0);
    await page.screenshot({ path: path.join(WP03B1F1_SHOTS, 'go-to-line-short-keyboard.png') });
    await field.fill('30');
    await page.keyboard.press('Enter');
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 30, visible: true, focused: true });

    for (const [name, viewport] of [
      ['desktop', { width: 1280, height: 800 }],
      ['390', { width: 390, height: 760 }],
      ['320', { width: 320, height: 640 }],
      ['short', { width: 1024, height: 420 }],
    ]) {
      await page.setViewportSize(viewport);
      await t.editor.click();
      await page.keyboard.press('Control+Home');
      // Keyboard activation from the toolbar.
      await t.tool('Go to line').focus();
      await page.keyboard.press('Enter');
      await shown(`${name} keyboard`);
      // Repeated invocation, focus back in the source: shown again.
      await t.editor.focus();
      await t.tool('Go to line').focus();
      await page.keyboard.press('Enter');
      await shown(`${name} repeated`);
      await close();
      // Pointer activation.
      await t.tool('Go to line').scrollIntoViewIfNeeded();
      await t.tool('Go to line').click();
      await shown(`${name} pointer`);
      await close();
      // Its shortcut from the source.
      await page.keyboard.press('Control+Alt+g');
      await shown(`${name} shortcut`);
      // Already in view: invoking it again scrolls nothing.
      await t.editor.focus();
      await page.waitForTimeout(400);
      const before = await regionTop();
      await page.keyboard.press('Control+Alt+g');
      await shown(`${name} shortcut again`);
      await page.waitForTimeout(400);
      expect(await regionTop(), `${name} unmoved`).toBe(before);
      await close();
      // With Find open and the help expanded, dirty.
      await page.keyboard.press('Control+f');
      await expect(t.dialog.locator('.cm-panel.cm-search')).toBeVisible();
      const help = t.dialog.getByRole('button', { name: 'Markdown help' });
      if ((await help.getAttribute('aria-expanded')) === 'false') {
        await help.scrollIntoViewIfNeeded();
        await help.click();
      }
      await expect(help).toHaveAttribute('aria-expanded', 'true');
      await t.editor.focus();
      await page.keyboard.press('Control+End');
      await page.keyboard.type('!');
      await t.tool('Go to line').focus();
      await page.keyboard.press('Enter');
      await shown(`${name} find help dirty`);
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B1F1_SHOTS, `go-to-line-${name}.png`) });
      await field.fill('3');
      await page.keyboard.press('Enter');
      await expect(panel).toHaveCount(0);
      // (With the help expanded and Find open, a 320px frame leaves the source
      // itself no visible height: the caret line is checked, not its visibility.)
      await expect.poll(() => caretFacts(page), { message: name }).toMatchObject({ line: 3, focused: true });
      await expect(t.dialog.locator('.cm-panel.cm-search')).toBeVisible();
      await t.dialog.locator('.cm-panel.cm-search input[name="search"]').focus();
      await page.keyboard.press('Escape');
      await expect(t.dialog.locator('.cm-panel.cm-search')).toHaveCount(0);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(WP03B1_NOTE);
      expect(await dirtyNow(t)).toBe(false);
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-1-F2: an IME composition's Enter in Go to Line is the composition's,
// and a closed panel takes its reveal with it.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP03B1F2_SHOTS = process.env.NOTES_WP03B1F2_SHOTS
  ? path.resolve(process.env.NOTES_WP03B1F2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-1-f2/', import.meta.url));
// Counts the source's caret moves from here on: every dispatch that sets a
// selection (CodeMirror's own Go to Line and CreatorCrate's alike).
const countNavigation = (page) => page.evaluate(() => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  window.__navigations = [];
  if (!view.__countingNavigation) {
    const dispatch = view.dispatch;
    view.dispatch = function counted(...args) {
      if (args.some((spec) => spec && spec.selection)) window.__navigations.push(Date.now());
      return dispatch.apply(this, args);
    };
    view.__countingNavigation = true;
  }
});
const navigations = (page) => page.evaluate(() => window.__navigations.length);
// The dialog's scrolling body (the one holding the editor).
const findRegion = (t) => t.dialog.evaluate((dialog) => {
  window.__region = [...dialog.querySelectorAll('*')].find((node) => {
    const { overflowY } = getComputedStyle(node);
    return (overflowY === 'auto' || overflowY === 'scroll') && node.scrollHeight > node.clientHeight + 1 && node.contains(document.querySelector('#content-editor'));
  });
  return Boolean(window.__region);
});

test('WP03B-1-F2 C: an Enter during an IME composition in Go to line confirms the composition and goes nowhere', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Compose Page', content: TWENTY, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    const { panel, field, go, status } = gotoParts(t);
    const cdp = await page.context().newCDPSession(page);
    // Every Enter keydown the page receives, as it arrives, and whether
    // anything cancelled its default once its dispatch was over.
    await page.evaluate(() => {
      window.__enters = [];
      window.addEventListener('keydown', (event) => {
        if (event.key !== 'Enter' && event.keyCode !== 13) return;
        const seen = { key: event.key, keyCode: event.keyCode, isComposing: event.isComposing, isTrusted: event.isTrusted };
        window.__enters.push(seen);
        setTimeout(() => { seen.defaultPrevented = event.defaultPrevented; });
      }, true);
    });
    const lastEnter = () => page.evaluate(() => window.__enters.at(-1));

    // As reported: caret on line 2, the panel opened, line 18 clicked, `+5`
    // composed and Enter pressed while composing.
    await t.editor.click();
    await caretAtLine(page, 2);
    await t.tool('Go to line').click();
    await expect(field).toHaveValue('2');
    await t.editor.locator('.cm-line').nth(17).click();
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 18 });
    await expect(panel).toBeVisible();
    await field.focus();
    await field.selectText();
    await countNavigation(page);
    await cdp.send('Input.imeSetComposition', { text: '+5', selectionStart: 2, selectionEnd: 2 });
    await page.keyboard.press('Enter');
    await page.waitForTimeout(200);
    // The native event: Enter, key code 13, composing, its default kept.
    expect(await lastEnter()).toEqual({ key: 'Enter', keyCode: 13, isComposing: true, isTrusted: true, defaultPrevented: false });
    await expect(panel).toBeVisible();
    await expect.poll(() => shadowActive(t)).toBe('line');
    expect(await navigations(page)).toBe(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 18 });
    await expect(status).toHaveText('');
    await expect(field).not.toHaveAttribute('aria-invalid', 'true');
    // Repeated composing Enters are the composition's too.
    await page.keyboard.press('Enter');
    await page.waitForTimeout(100);
    await expect(panel).toBeVisible();
    expect(await navigations(page)).toBe(0);
    // The composition ends with its text; the next Enter is ordinary and
    // reads the source as it is now: 18 + 5 past the end, line 20.
    await cdp.send('Input.insertText', { text: '+5' });
    await expect(field).toHaveValue('+5');
    await page.keyboard.press('Enter');
    expect(await lastEnter()).toMatchObject({ isComposing: false });
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: lineStartIn(TWENTY, 20), line: 20, focused: true });
    expect(await navigations(page)).toBe(1);
    await expect(status).toHaveText('There is no line 23; the note has 20 lines. Moved to line 20.');
    expect(await t.markdown()).toBe(TWENTY);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();

    // Ordinary Enter and Go each move once.
    await countNavigation(page);
    await t.tool('Go to line').click();
    await field.fill('5');
    await field.press('Enter');
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 5 });
    expect(await navigations(page)).toBe(1);
    await countNavigation(page);
    await t.tool('Go to line').click();
    await field.fill('9');
    await go.click();
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 9, focused: true });
    expect(await navigations(page)).toBe(1);

    // A composition's Escape stays the composition's; once it ends, Escape closes.
    await countNavigation(page);
    await t.tool('Go to line').click();
    await field.fill('');
    await cdp.send('Input.imeSetComposition', { text: '3', selectionStart: 1, selectionEnd: 1 });
    await page.keyboard.press('Escape');
    await page.waitForTimeout(200);
    await expect(panel).toBeVisible();
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    // Then Enter while still composing: still nothing.
    await page.keyboard.press('Enter');
    await page.waitForTimeout(100);
    await expect(panel).toBeVisible();
    await cdp.send('Input.imeSetComposition', { text: '', selectionStart: 0, selectionEnd: 0 });
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(t.editor).toBeFocused();
    expect(await navigations(page)).toBe(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 9 });

    // A dirty draft and its Undo history stay as they were through it all.
    await page.keyboard.press('Control+End');
    await page.keyboard.type(' typed');
    const draft = `${TWENTY} typed`;
    expect(await t.markdown()).toBe(draft);
    await countNavigation(page);
    await t.tool('Go to line').click();
    await field.selectText();
    await cdp.send('Input.imeSetComposition', { text: '4', selectionStart: 1, selectionEnd: 1 });
    await page.keyboard.press('Enter');
    await page.waitForTimeout(100);
    await expect(panel).toBeVisible();
    expect(await navigations(page)).toBe(0);
    await cdp.send('Input.insertText', { text: '4' });
    await page.keyboard.press('Enter');
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ line: 4 });
    expect(await navigations(page)).toBe(1);
    expect(await t.markdown()).toBe(draft);
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(TWENTY);
    expect(await dirtyNow(t)).toBe(false);

    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-1-F3: a composing Enter holds only the Go to line form that took
// it. Each run is one JavaScript task: a composing Enter (keydown and
// keypress, as Chromium sends them) and the implicit submission it would
// make, then whatever replaces or reopens the panel, then the new panel's
// own entry, all before any timer the old panel left could run.
const sameTaskGoto = (t, steps) => t.dialog.locator('#note-form').evaluate(async (noteForm, list) => {
  const host = document.querySelector('#content-editor');
  const root = host.shadowRoot;
  const named = (name) => [...document.querySelectorAll('[role="toolbar"] button'), ...root.querySelectorAll('[role="toolbar"] button')]
    .find((button) => (button.getAttribute('aria-label') || button.textContent).trim().startsWith(name));
  const panelForm = () => root.querySelector('.cm-goto-line form');
  window.__formIds ??= new WeakMap();
  window.__formCount ??= 0;
  const idOf = (form) => {
    if (!form) return null;
    if (!window.__formIds.has(form)) window.__formIds.set(form, (window.__formCount += 1));
    return window.__formIds.get(form);
  };
  const enter = (target, isComposing) => {
    for (const type of ['keydown', 'keypress']) {
      target.dispatchEvent(new KeyboardEvent(type, { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, isComposing, bubbles: true, cancelable: true, composed: true }));
    }
  };
  const log = [];
  for (const [action, arg] of list) {
    const form = panelForm();
    if (action === 'compose') {
      enter(form.elements.line, true);
      // The implicit submission the composing keypress makes.
      const submit = new Event('submit', { bubbles: true, cancelable: true });
      form.dispatchEvent(submit);
      log.push({ step: 'compose', form: idOf(form), refused: submit.defaultPrevented, open: Boolean(panelForm()) });
      continue;
    }
    if (action === 'open') named('Go to line').click();
    // CodeMirror closes a dialog a few microtasks on: still this task, before any timer.
    if (action === 'drain') for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
    if (action === 'reset') noteForm.__creatorCrateNotesEditor.resetMarkdown(arg);
    if (action === 'close') form.closest('.cm-goto-line').querySelector('.cm-dialog-close').click();
    if (action === 'fill') form.elements.line.value = arg;
    if (action === 'go') [...form.querySelectorAll('button')].find((button) => button.textContent.trim() === 'Go').click();
    if (action === 'enter') enter(form.elements.line, false);
    // Queued now, run after the end of every hold made so far in this task
    // and before any made later: it submits the form open at that time.
    if (action === 'probe') {
      setTimeout(() => {
        const current = panelForm();
        const submit = new Event('submit', { bubbles: true, cancelable: true });
        current.dispatchEvent(submit);
        window.__probe = { form: idOf(current), refused: submit.defaultPrevented };
      });
    }
    log.push({ step: action, form: idOf(panelForm()), acted: idOf(form), navigations: window.__navigations?.length });
  }
  return log;
}, steps);

test('WP03B-1-F3: a composing Enter holds only its own Go to line form; a panel that replaces it, in the same task, goes at once', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Compose Reset Page', content: TWENTY, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();
    await t.open(note);
    const { panel } = gotoParts(t);
    const settle = () => page.waitForTimeout(150);
    await t.editor.click();

    // A: as reported. Composing Enter, reset, reopen, "2", Go: one task.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await countNavigation(page);
    let log = await sameTaskGoto(t, [['compose'], ['reset', 'one\ntwo'], ['open'], ['fill', '2'], ['go']]);
    // The old form's own implicit submission was turned down; the
    // replacement's Go was its own, went at once and closed it.
    expect(log[0]).toMatchObject({ step: 'compose', refused: true, open: true });
    expect(log[2].form).not.toBe(log[0].form);
    expect(log[4]).toMatchObject({ step: 'go', acted: log[2].form, navigations: 1 });
    expect(await navigations(page)).toBe(1);
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 4, line: 2, column: 0, focused: true });
    expect(await t.markdown()).toBe('one\ntwo');
    const dirtyAfterReset = await dirtyNow(t);
    await expect(t.tool('Undo')).toBeDisabled();
    await settle();

    // B: composing Enter, ×, reopen and Enter "1", one task (the close
    // settling in its microtasks, as CodeMirror closes a dialog).
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await countNavigation(page);
    log = await sameTaskGoto(t, [['compose'], ['close'], ['drain'], ['open'], ['fill', '1'], ['enter']]);
    expect(log[0]).toMatchObject({ refused: true, open: true });
    // Closed within the task, and a new form opened in it.
    expect(log[2]).toMatchObject({ step: 'drain', form: null });
    expect(log[3].form).not.toBe(log[0].form);
    expect(log[5]).toMatchObject({ step: 'enter', acted: log[3].form, navigations: 1 });
    expect(await navigations(page)).toBe(1);
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1, focused: true });
    await settle();

    // D and E: repeated composing Enters in one panel are all held; a
    // replacement panel holds its own composing Enter before the old hold's
    // end can run, and the old end (after this task) never cancels it.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await countNavigation(page);
    log = await sameTaskGoto(t, [['compose'], ['compose'], ['compose'], ['reset', 'one\ntwo'], ['open'], ['fill', '2'], ['compose']]);
    expect(log.filter(({ step }) => step === 'compose').map(({ refused, open }) => [refused, open]))
      .toEqual([[true, true], [true, true], [true, true], [true, true]]);
    expect(log[0].form).toBe(log[2].form);
    expect(log[6].form).toBe(log[4].form);
    expect(log[6].form).not.toBe(log[0].form);
    expect(await navigations(page)).toBe(0);
    await expect(panel).toBeVisible();
    // The composition over (a later task), the replacement's Go goes once (F).
    await settle();
    log = await sameTaskGoto(t, [['go']]);
    expect(log[0]).toMatchObject({ step: 'go', navigations: 1 });
    expect(await navigations(page)).toBe(1);
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 4, line: 2, focused: true });

    // E: the old form's delayed end runs between the replacement's hold and
    // its own end; a probe queued between the two finds the replacement's
    // implicit submission still turned down, nothing moved.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await countNavigation(page);
    log = await sameTaskGoto(t, [['compose'], ['probe'], ['reset', 'one\ntwo'], ['open'], ['fill', '1'], ['compose']]);
    const replacement = log[5].form;
    expect(log[5]).toMatchObject({ refused: true, open: true });
    expect(replacement).not.toBe(log[0].form);
    await settle();
    expect(await page.evaluate(() => window.__probe)).toEqual({ form: replacement, refused: true });
    await expect(panel).toBeVisible();
    expect(await navigations(page)).toBe(0);
    // A task later both ends have run; the replacement's ordinary Enter goes once (F).
    log = await sameTaskGoto(t, [['enter']]);
    expect(log[0]).toMatchObject({ acted: replacement, navigations: 1 });
    expect(await navigations(page)).toBe(1);
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 0, line: 1, focused: true });
    expect(await t.markdown()).toBe('one\ntwo');
    expect(await dirtyNow(t)).toBe(dirtyAfterReset);
    await expect(t.tool('Undo')).toBeDisabled();

    // C: composing Enter, then the editor goes (dialog closed) and another
    // note's editor comes; its panel goes at once.
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    log = await sameTaskGoto(t, [['compose']]);
    expect(log[0]).toMatchObject({ refused: true, open: true });
    await t.close.click();
    if (await t.confirmation.isVisible()) await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(t.beta);
    await expect(t.editor).toContainText('Beta body');
    await t.editor.click();
    await t.tool('Go to line').click();
    await expect(panel).toBeVisible();
    await countNavigation(page);
    log = await sameTaskGoto(t, [['fill', '1:3'], ['go']]);
    expect(log[1]).toMatchObject({ step: 'go', navigations: 1 });
    expect(await navigations(page)).toBe(1);
    await expect(panel).toHaveCount(0);
    await expect.poll(() => caretFacts(page)).toMatchObject({ head: 3, line: 1, focused: true });
    expect(await t.markdown()).toBe('Beta body');
    expect(await dirtyNow(t)).toBe(false);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await page.waitForTimeout(1500);

    expect(t.saved(note).content).toBe(TWENTY);
    expect(t.log.posts).toHaveLength(0);
    expect(errors).toEqual([]);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-1-F2 F: a Go to line reveal stops when its panel closes, and newer scrolling runs on', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B1F2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Reveal Stop Page', content: WP03B1_NOTE, projectIds: [t.project.id] });
    await t.visit();
    const { panel } = gotoParts(t);
    await page.setViewportSize({ width: 1024, height: 420 });
    await page.emulateMedia({ reducedMotion: 'no-preference' });
    await t.open(note);
    expect(await findRegion(t)).toBe(true);
    // The scroll when a dismissal's key or press first arrives; and, when
    // armed, a call out at the reveal's first movement, so the dismissal
    // (trusted input) comes while it is still moving.
    let onMoving = null;
    await page.exposeFunction('__wp03b1f2Moving', (where) => onMoving?.(where));
    const armRegion = () => page.evaluate(() => {
      window.__dismissedAt = null;
      window.__armed = null;
      if (window.__armedRegion === window.__region) return;
      window.__armedRegion = window.__region;
      window.__region.addEventListener('scroll', () => {
        if (window.__armed === null || window.__region.scrollTop <= window.__armed + 2) return;
        window.__armed = null;
        // An in-page dismissal, made at this very movement.
        if (window.__inPage) {
          window.__dismissedAt = window.__region.scrollTop;
          window.__inPage();
          window.__inPage = null;
        }
        window.__wp03b1f2Moving(window.__closeAt());
      });
    });
    await armRegion();
    await page.evaluate(() => {
      // Where the panel's × is now, for a press on it.
      window.__closeAt = () => {
        const close = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-goto-line .cm-dialog-close');
        if (!close) return null;
        const box = close.getBoundingClientRect();
        return { x: box.left + box.width / 2, y: box.top + box.height / 2 };
      };
      const seen = () => { if (window.__dismissedAt === null && window.__armed === null) window.__dismissedAt = window.__region.scrollTop; };
      window.addEventListener('keydown', (event) => { if (event.key === 'Escape' || event.key === 'Enter') seen(); }, true);
      window.addEventListener('pointerdown', seen, true);
    });
    const top = () => page.evaluate(() => window.__region.scrollTop);
    // Where the dialog comes to rest: no movement for 400ms.
    const rest = () => page.evaluate(async () => {
      const region = window.__region;
      let last = region.scrollTop;
      let still = 0;
      const began = performance.now();
      while (still < 400 && performance.now() - began < 5000) {
        await new Promise((done) => setTimeout(done, 50));
        if (Math.abs(region.scrollTop - last) < 0.5) still += 50;
        else { still = 0; last = region.scrollTop; }
      }
      return region.scrollTop;
    });
    // The reported start: the source at its top, the toolbar's Go to line focused.
    const ready = async () => {
      await t.editor.click();
      await page.keyboard.press('Control+Home');
      await rest();
      await t.tool('Go to line').focus();
      await rest();
      // The dialog's body back at its top, at once, for the same start each time.
      await page.evaluate(() => {
        window.__region.scrollTo({ top: 0, behavior: 'instant' });
        window.__dismissedAt = null;
      });
      return rest();
    };
    // Opens it by Enter and, once the reveal has moved the dialog, runs
    // `then` (the dismissal) at once.
    const openMoving = (start, then = async () => {}) => new Promise((resolve, reject) => {
      onMoving = (where) => {
        onMoving = null;
        then(where).then(resolve, reject);
      };
      // Armed before the key, so the first movement is never missed.
      page.evaluate((from) => {
        window.__dismissedAt = null;
        window.__armed = from;
      }, start)
        .then(() => page.keyboard.press('Enter'))
        .catch(reject);
    });
    const sourceKept = async (name) => {
      await expect(panel, name).toHaveCount(0);
      await expect(t.editor, name).toBeFocused();
      expect(await t.markdown(), name).toBe(WP03B1_NOTE);
      expect(await dirtyNow(t), name).toBe(false);
    };

    // The reveal's own resting place, left to run.
    const start = await ready();
    await page.keyboard.press('Enter');
    await expect(panel).toBeVisible();
    const revealed = await rest();
    expect(revealed - start, 'a reveal is needed').toBeGreaterThan(40);
    await expect.poll(() => shadowActive(t)).toBe('line');
    await page.keyboard.press('Escape');
    await sourceKept('full reveal');
    // Nothing scrolls the dialog after a finished reveal's panel closes.
    expect(await rest()).toBe(revealed);

    // Each dismissal, made while the reveal is moving: the dialog stops short
    // of the closed panel's place and stays there. A dismissal that came only
    // after the reveal had finished proves nothing, so it is tried again.
    const dismissMoving = async (name, dismiss, { kept = sourceKept, arm = async () => {} } = {}) => {
      for (let attempt = 0; attempt < 10; attempt += 1) {
        const from = await ready();
        await arm();
        expect(Math.abs(from - start), `${name} start`).toBeLessThan(2);
        await openMoving(from, dismiss);
        const at = await page.evaluate(() => window.__dismissedAt);
        // A press can miss a × that moved under it: no sample, tried again.
        if (await panel.count()) {
          console.log(`WP03B-1-F2 ${name} attempt ${attempt}: missed the moving control`);
          await gotoParts(t).closeButton.click();
          await expect(panel).toHaveCount(0);
          continue;
        }
        const ended = await rest();
        await kept(name);
        if (at === null || at >= revealed - 1) continue;
        expect(at, `${name} dismissed while moving`).toBeGreaterThan(from);
        expect(ended, `${name} stopped short of the closed panel's place`).toBeLessThan(revealed - 1);
        // And stays put.
        await page.waitForTimeout(300);
        expect(await top(), `${name} at rest`).toBe(ended);
        console.log(`WP03B-1-F2 ${name}: start ${from}, dismissed at ${at}, rested at ${ended}, obsolete target ${revealed}`);
        return { from, at, ended };
      }
      throw new Error(`${name}: the reveal finished before every dismissal`);
    };

    // As reported: Escape (trusted keyboard) as the reveal begins.
    await dismissMoving('Escape', () => page.keyboard.press('Escape'));
    await page.mouse.move(0, 0);
    await page.screenshot({ path: path.join(WP03B1F2_SHOTS, 'go-to-line-escape-mid-reveal.png') });
    // × activated at the reveal's first movement. A trusted press cannot be
    // aimed at a × moving tens of pixels a frame, and Tab to it takes longer
    // than the reveal; Escape above closes through this same × (and the
    // dialog's own Close, which stays put, is pressed below).
    await dismissMoving('close button', async () => {}, {
      arm: () => page.evaluate(() => {
        window.__inPage = () => document.querySelector('#content-editor').shadowRoot.querySelector('.cm-goto-line .cm-dialog-close').click();
      }),
    });
    // A successful Go (Enter on the entry, the current line): the caret's own
    // scroll, at the source's top, is free to run and keeps the caret in view.
    await dismissMoving('Go', () => page.keyboard.press('Enter'), {
      kept: async (name) => {
        await sourceKept(name);
        await expect.poll(() => caretFacts(page), { message: name }).toMatchObject({ line: 1, visible: true, focused: true });
      },
    });
    // A reset with the panel open.
    await dismissMoving('reset', () => t.dialog.locator('#note-form').evaluate((form, text) => {
      window.__dismissedAt = window.__region.scrollTop;
      form.__creatorCrateNotesEditor.resetMarkdown(text);
    }, WP03B1_NOTE));

    // Rapid close and reopen: the new panel's reveal runs to the end.
    await ready();
    await openMoving(start, async () => {
      await page.keyboard.press('Escape');
      await page.keyboard.press('Control+Alt+g');
    });
    await expect(panel).toBeVisible();
    await expect.poll(() => shadowActive(t)).toBe('line');
    expect(Math.abs((await rest()) - revealed), 'reopened panel revealed').toBeLessThan(2);
    await page.keyboard.press('Escape');
    await sourceKept('reopened');
    // A newer reveal (the shortcut again, from the source) replaces a moving
    // one, and is not stopped by it.
    await ready();
    await openMoving(start, async () => {
      await t.editor.focus();
      await page.keyboard.press('Control+Alt+g');
    });
    await expect.poll(() => shadowActive(t)).toBe('line');
    expect(Math.abs((await rest()) - revealed), 'newer reveal ran on').toBeLessThan(2);
    await page.keyboard.press('Escape');
    await sourceKept('newer');
    // Already in view: nothing to reveal, nothing moves.
    await ready();
    await page.keyboard.press('Enter');
    await expect.poll(() => shadowActive(t)).toBe('line');
    const second = await rest();
    expect(Math.abs(second - revealed), 'shown').toBeLessThan(2);
    await t.editor.focus();
    await page.keyboard.press('Control+Alt+g');
    await expect.poll(() => shadowActive(t)).toBe('line');
    expect(await rest()).toBe(second);
    await page.keyboard.press('Escape');
    await sourceKept('already shown');

    // A reveal still waiting for its frame never starts once its panel
    // closes: the dialog ends where focus returning to the source from the
    // toolbar alone puts it (the source's own scroll), not at the panel.
    await ready();
    await t.tool('Go to line').evaluate(() => {
      document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view.focus();
    });
    const sourceOnly = await rest();
    await ready();
    await t.tool('Go to line').evaluate((button) => {
      button.click();
      const host = document.querySelector('#content-editor');
      host.shadowRoot.querySelector('.cm-goto-line .cm-dialog-close').click();
    });
    await sourceKept('queued');
    const queued = await rest();
    console.log(`WP03B-1-F2 queued: rested at ${queued}, source focus alone ${sourceOnly}, obsolete target ${revealed}`);
    expect(Math.abs(queued - sourceOnly), 'queued reveal never ran').toBeLessThan(2);
    expect(queued).toBeLessThan(revealed - 1);

    // Reduced motion: the reveal is immediate, so there is nothing to stop.
    await page.emulateMedia({ reducedMotion: 'reduce' });
    const reducedFrom = await ready();
    await page.keyboard.press('Enter');
    await expect(panel).toBeVisible();
    await expect.poll(() => shadowActive(t)).toBe('line');
    const reduced = await rest();
    expect(reduced - reducedFrom).toBeGreaterThan(40);
    await page.keyboard.press('Escape');
    await sourceKept('reduced');
    expect(await rest()).toBe(reduced);
    await page.emulateMedia({ reducedMotion: 'no-preference' });

    // Dialog close (trusted pointer) while the reveal moves: no error, and the
    // next editor's panel reveals normally.
    await ready();
    const closeBox = await t.close.evaluate((button) => button.getBoundingClientRect().toJSON());
    await openMoving(start, () => page.mouse.click(closeBox.x + closeBox.width / 2, closeBox.y + closeBox.height / 2));
    await expect(t.dialog).toBeHidden();
    await page.waitForTimeout(1500);
    await t.open(note);
    expect(await findRegion(t)).toBe(true);
    await armRegion();
    const again = await ready();
    await page.keyboard.press('Enter');
    await expect(panel).toBeVisible();
    expect((await rest()) - again).toBeGreaterThan(40);
    await expect.poll(() => shadowActive(t)).toBe('line');
    await page.keyboard.press('Escape');
    await sourceKept('after close');

    await page.setViewportSize({ width: 1280, height: 800 });
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-2: tables are made at a chosen size and changed row by row and column
// by column from the Edit table menu, at the cursor, as one Undo step each;
// an edit that cannot apply there changes nothing and says why.
// A rerun may keep the reviewed screenshots by writing its own elsewhere.
const WP03B2_SHOTS = process.env.NOTES_WP03B2_SHOTS
  ? path.resolve(process.env.NOTES_WP03B2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-2/', import.meta.url));
const WP03B2_NOTE = [
  'Intro line  ',
  'with a hard break.',
  '',
  '| Name | Role | Notes |',
  '| :--- | :---: | ---: |',
  '| Ada | Lead | x \\| y |',
  '| Bo | `a\\|b` | **bold** |',
  '',
  'Between the tables.',
  '',
  '| Other |',
  '| ----- |',
  '| keep |',
  '',
  '```',
  '| not | a table |',
  '| --- | --- |',
  '```',
  '',
  'Outro',
].join('\n');
const wp03b2Tables = (source) => [...renderMarkdown(source).matchAll(/<table>([\s\S]*?)<\/table>/g)]
  .map(([, body]) => [...body.matchAll(/<tr>([\s\S]*?)<\/tr>/g)]
    .map(([, row]) => [...row.matchAll(/<t[hd]>([\s\S]*?)<\/t[hd]>/g)].map(([, cell]) => cell)));
const wp03b2Table = (columns, rows) => {
  const headers = Array.from({ length: columns }, (_, index) => `Column ${index + 1}`);
  const row = (cells) => `| ${cells.join(' | ')} |`;
  return [row(headers), row(headers.map((h) => '-'.repeat(h.length))),
    ...Array.from({ length: rows }, () => row(headers.map((h) => ' '.repeat(h.length))))].join('\n');
};
function wp03b2Tools(page, t) {
  const menu = t.dialog.getByRole('menu', { name: 'Edit table' });
  const item = (name) => menu.getByRole('menuitem', { name, exact: true });
  return {
    menu,
    item,
    status: t.dialog.locator('.notes-cm-status'),
    // A caret `offset` characters into the source's only `needle`.
    caretAt: async (needle, offset = 0) => {
      const source = await t.markdown();
      expect(source.split(needle).length, needle).toBe(2);
      const at = source.indexOf(needle) + offset;
      await selectSource(page, [[at, at]]);
      return at;
    },
    // An edit marked unavailable (aria-disabled) is still chosen as a
    // keyboard user would: focused, then Enter.
    pick: async (name) => {
      await t.tool('Edit table').click();
      await expect(menu).toBeVisible();
      if (await item(name).getAttribute('aria-disabled') === 'true') {
        await item(name).focus();
        await page.keyboard.press('Enter');
      } else {
        await item(name).click();
      }
      await expect(menu).toBeHidden();
    },
    disabledItems: () => menu.locator('[role="menuitem"]').evaluateAll((entries) => entries
      .filter((entry) => entry.getAttribute('aria-disabled') === 'true').map((entry) => entry.textContent)),
  };
}

test('WP03B-2 A: Insert table takes only a valid size, inserts it as one Undo step, and Escape or an outside press change nothing', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toContain("style-src 'self'");
    expect(response.headers()['content-security-policy']).not.toMatch(/style-src [^;]*unsafe-inline/);
    const source = 'Intro  \nline two\n\nOutro';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Table Page', content: source, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const form = t.dialog.getByRole('dialog', { name: 'Insert table' });
    const columns = form.getByLabel('Columns');
    const rows = form.getByLabel('Rows');
    const error = form.locator('.notes-cm-size-error');
    const insert = form.getByRole('button', { name: 'Insert', exact: true });
    const blank = source.indexOf('\n\nOutro') + 1;
    await selectSource(page, [[blank, blank]]);

    // The form: labelled fields within their limits, a note of them, Insert.
    await t.tool('Insert table').click();
    await expect(form).toBeVisible();
    await expect(columns).toBeFocused();
    await expect(columns).toHaveValue('3');
    await expect(rows).toHaveValue('2');
    await expect(columns).toHaveAttribute('min', '1');
    await expect(columns).toHaveAttribute('max', '10');
    await expect(rows).toHaveAttribute('max', '20');
    await expect(form.locator('.notes-cm-size-hint')).toHaveText('Up to 10 columns and 20 rows below the header.');
    await expect(columns).toHaveAccessibleDescription('Up to 10 columns and 20 rows below the header.');
    await expect(error).toBeHidden();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'insert-table-form.png') });
    // Escape closes it alone, focus back on its button, nothing changed.
    await page.keyboard.press('Escape');
    await expect(form).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await expect(t.tool('Insert table')).toBeFocused();
    expect(await t.markdown()).toBe(source);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    // A press outside closes it, nothing changed.
    await t.tool('Insert table').click();
    await expect(form).toBeVisible();
    await t.title.click();
    await expect(form).toBeHidden();
    expect(await t.markdown()).toBe(source);
    expect(await dirtyNow(t)).toBe(false);

    // An invalid size inserts nothing: the form stays on the field, saying why.
    await selectSource(page, [[blank, blank]]);
    await t.tool('Insert table').click();
    for (const [c, r, field, message] of [
      ['11', '2', columns, 'Enter a whole number of columns from 1 to 10.'],
      ['2.5', '2', columns, 'Enter a whole number of columns from 1 to 10.'],
      ['', '2', columns, 'Enter a whole number of columns from 1 to 10.'],
      ['-1', '2', columns, 'Enter a whole number of columns from 1 to 10.'],
      ['3', '21', rows, 'Enter a whole number of rows from 1 to 20.'],
      ['3', '0', rows, 'Enter a whole number of rows from 1 to 20.'],
      ['0', '1000', columns, 'Enter a whole number of columns from 1 to 10. Enter a whole number of rows from 1 to 20.'],
    ]) {
      await columns.fill(c);
      await rows.fill(r);
      await insert.click();
      await expect(form).toBeVisible();
      await expect(error).toHaveText(message);
      await expect(field).toHaveAttribute('aria-invalid', 'true');
      await expect(field).toBeFocused();
      expect(await t.markdown()).toBe(source);
      expect(await dirtyNow(t)).toBe(false);
    }
    await expect(rows).toHaveAttribute('aria-invalid', 'true');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'insert-table-invalid-size.png') });

    // The largest table, from the keyboard: 10 columns, 20 rows below the header.
    await columns.fill('10');
    await rows.fill('20');
    await rows.press('Enter');
    await expect(form).toBeHidden();
    const largest = `Intro  \nline two\n\n${wp03b2Table(10, 20)}\n\nOutro`;
    await expect.poll(t.markdown).toBe(largest);
    const shown = wp03b2Tables(largest);
    expect(shown).toHaveLength(1);
    expect(shown[0]).toHaveLength(21);
    expect(shown[0].every((cells) => cells.length === 10)).toBe(true);
    await expect(t.editor).toBeFocused();
    const start = largest.indexOf('| Column 1') + 2;
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[start, start + 'Column 1'.length]] });
    expect(await dirtyNow(t)).toBe(true);
    // One Undo step: Undo restores the source exactly (clean), Redo the table.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);
    expect(await dirtyNow(t)).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(largest);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);

    // A typical table after the paragraph's last line; the error is gone on reopening.
    const end = source.indexOf('line two') + 'line two'.length;
    await selectSource(page, [[end, end]]);
    await t.tool('Insert table').click();
    await expect(error).toBeHidden();
    await expect(columns).not.toHaveAttribute('aria-invalid');
    await columns.fill('3');
    await rows.fill('2');
    await insert.click();
    const typical = `Intro  \nline two\n\n${wp03b2Table(3, 2)}\n\nOutro`;
    await expect.poll(t.markdown).toBe(typical);
    expect(renderMarkdown(typical)).toMatch(/^<p>Intro<br \/>\nline two<\/p>\n<table>[\s\S]*<\/table>\n<p>Outro<\/p>\n$/);
    await page.keyboard.type('Name');
    await expect.poll(t.markdown).toContain('| Name | Column 2 | Column 3 |');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'insert-table-typical.png') });

    // In a list or code a table is refused: said, nothing changed.
    await freshSource(page, t, '- item\n- next');
    const draft = await t.markdown();
    await selectSource(page, [[6, 6]]);
    await t.tool('Insert table').click();
    await columns.fill('2');
    await rows.fill('1');
    await insert.click();
    await expect(t.dialog.locator('.notes-cm-status')).toHaveText(/not inside a list, quote, code or raw HTML/);
    expect(await t.markdown()).toBe(draft);
    expect(await dirtyNow(t)).toBe(true);
    await expect(t.editor).toBeFocused();

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2 B–E: Edit table inserts and deletes rows and columns at the cursor, keeping cells, alignments and the source around them', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Table Edit Page', content: WP03B2_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const NOTE = WP03B2_NOTE;
    const edit = t.tool('Edit table');

    // E: named, styled tooltip and help; available only with the cursor in a table.
    await x.caretAt('Intro');
    await expect(edit).toBeDisabled();
    await expect(edit).toHaveAttribute('aria-haspopup', 'menu');
    await expect(edit).toHaveAttribute('aria-expanded', 'false');
    await expect(edit).toHaveClass(/asset-tooltip/);
    await expect(edit).toHaveAttribute('data-tooltip', 'Edit table');
    expect(await edit.getAttribute('title')).toBeNull();
    await expect(edit).toHaveAccessibleDescription(/^With the cursor in a table: insert a row above or below its row/);
    await x.caretAt('| not', 2);
    await expect(edit).toBeDisabled();
    await x.caretAt('Between');
    await expect(edit).toBeDisabled();
    await x.caretAt('| Name', 2);
    await expect(edit).toBeEnabled();
    const help = t.dialog.locator('.notes-cm-help');
    await help.locator('.notes-cm-help-toggle').click();
    await expect(help.locator('.notes-cm-help-topic[data-current]')).toHaveAttribute('data-topic', 'table');
    // WP03B-2-F1: condensed to one line, still naming Edit table.
    await expect(help.locator('.notes-cm-help-topic[data-current] .notes-cm-help-description')).toContainText('In a table, use Edit table.');
    await edit.hover();
    await expect(help.locator('.notes-cm-help-topic[data-current] .notes-cm-help-name')).toHaveText('Edit table');
    await expect.poll(async () => (await tooltipFacts(edit)).opacity).toBe('1');
    expect((await tooltipFacts(edit)).content).toBe('"Edit table"');
    await page.mouse.move(0, 0);

    // In the header: keyboard opening, the edits listed, those that cannot
    // apply there marked; navigation and Escape change nothing.
    await edit.focus();
    await page.keyboard.press('ArrowDown');
    await expect(x.menu).toBeVisible();
    await expect(edit).toHaveAttribute('aria-expanded', 'true');
    await expect(x.menu.getByRole('menuitem')).toHaveText([
      'Insert row above', 'Insert row below', 'Delete row', 'Insert column left', 'Insert column right', 'Delete column',
    ]);
    expect(await x.disabledItems()).toEqual(['Insert row above', 'Delete row']);
    await expect(x.item('Insert row below')).toBeFocused();
    await page.keyboard.press('ArrowDown');
    await expect(x.item('Delete row')).toBeFocused();
    await page.keyboard.press('End');
    await expect(x.item('Delete column')).toBeFocused();
    await page.keyboard.press('Home');
    await expect(x.item('Insert row above')).toBeFocused();
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'edit-table-menu-header.png') });
    await page.keyboard.press('Escape');
    await expect(x.menu).toBeHidden();
    await expect(t.dialog).toBeVisible();
    await expect(edit).toBeFocused();
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    // Choosing one that cannot apply says why, changing nothing.
    await x.pick('Insert row above');
    await expect(x.status).toHaveText('Rows go below the header and its delimiter row; choose Insert row below.');
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.editor).toBeFocused();
    // From the delimiter row too.
    await x.caretAt(':---:', 2);
    await t.tool('Edit table').click();
    expect(await x.disabledItems()).toEqual(['Insert row above', 'Delete row']);
    await page.keyboard.press('Escape');

    // B: rows. Above the first data row; the caret goes into it.
    const blankRow = '|   |   |   |';
    await x.caretAt('| Ada', 2);
    await t.tool('Edit table').click();
    expect(await x.disabledItems()).toEqual([]);
    await x.item('Insert row above').click();
    const above = NOTE.replace('| Ada |', `${blankRow}\n| Ada |`);
    await expect.poll(t.markdown).toBe(above);
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.type('N');
    await expect.poll(t.markdown).toBe(NOTE.replace('| Ada |', '| N  |   |   |\n| Ada |'));
    // Typing is its own Undo step, then the row.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(above);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(above);
    await page.keyboard.press('Control+z');
    // Below the last data row; the second table and the code are untouched.
    await x.caretAt('**bold**', 3);
    await x.pick('Insert row below');
    const below = NOTE.replace('| **bold** |', `| **bold** |\n${blankRow}`);
    await expect.poll(t.markdown).toBe(below);
    expect(wp03b2Tables(below).map((table) => table.length)).toEqual([4, 2]);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'edit-table-row-inserted.png') });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    // Delete a row: its cells (escaped pipe included) come back with Undo.
    await x.caretAt('x \\| y', 1);
    await x.pick('Delete row');
    const deleted = NOTE.replace('| Ada | Lead | x \\| y |\n', '');
    await expect.poll(t.markdown).toBe(deleted);
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[deleted.indexOf('**bold**'), deleted.indexOf('**bold**')]] });
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(deleted);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // C: columns. Left of Role: the other alignments, the escaped pipe and
    // the code span's pipe all kept.
    await x.caretAt('Lead', 1);
    await x.pick('Insert column left');
    const left = NOTE
      .replace('| Name | Role | Notes |', '| Name |   | Role | Notes |')
      .replace('| :--- | :---: | ---: |', '| :--- | --- | :---: | ---: |')
      .replace('| Ada | Lead |', '| Ada |   | Lead |')
      .replace('| Bo | `a', '| Bo |   | `a');
    await expect.poll(t.markdown).toBe(left);
    expect(wp03b2Tables(left)[0]).toEqual([
      ['Name', '', 'Role', 'Notes'], ['Ada', '', 'Lead', 'x | y'], ['Bo', '', '<code>a|b</code>', '<strong>bold</strong>'],
    ]);
    await page.keyboard.type('Z');
    await expect.poll(t.markdown).toContain('| Ada | Z  | Lead |');
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    // Right of the last column, from the delimiter row: the new header cell takes the caret.
    await x.caretAt(' ---: |', 3);
    await x.pick('Insert column right');
    const right = NOTE
      .replace('| Name | Role | Notes |', '| Name | Role | Notes |   |')
      .replace('| :--- | :---: | ---: |', '| :--- | :---: | ---: | --- |')
      .replace('x \\| y |', 'x \\| y |   |')
      .replace('**bold** |', '**bold** |   |');
    await expect.poll(t.markdown).toBe(right);
    await page.keyboard.type('More');
    await expect.poll(t.markdown).toContain('| Name | Role | Notes | More  |');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'edit-table-column-inserted.png') });
    await page.keyboard.press('Control+z');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    // Delete the Role column: every row, its delimiter cell; Undo restores every cell.
    await x.caretAt('`a\\|b`', 1);
    await x.pick('Delete column');
    const narrower = NOTE
      .replace('| Name | Role | Notes |', '| Name | Notes |')
      .replace('| :--- | :---: | ---: |', '| :--- | ---: |')
      .replace('| Ada | Lead |', '| Ada |')
      .replace('| Bo | `a\\|b` |', '| Bo |');
    await expect.poll(t.markdown).toBe(narrower);
    expect(wp03b2Tables(narrower)[0]).toEqual([['Name', 'Notes'], ['Ada', 'x | y'], ['Bo', '<strong>bold</strong>']]);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(narrower);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    // The one-column table keeps its column.
    await x.caretAt('keep', 1);
    await t.tool('Edit table').click();
    expect(await x.disabledItems()).toEqual(['Delete column']);
    await x.item('Delete column').focus();
    await page.keyboard.press('Enter');
    await expect(x.status).toHaveText('A table keeps at least one column; its last column cannot be deleted.');
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // D: a table the renderer could read differently is refused whole, and
    // an already changed draft stays as it is.
    const ragged = `${NOTE}\n\n| A | B |\n| - | - |\n| 1 | 2 | 3 |`;
    await freshSource(page, t, ragged);
    await x.caretAt('| 1 | 2 | 3', 2);
    await t.tool('Edit table').click();
    await expect(x.menu.locator('.notes-cm-menu-note')).toHaveText('This table is too complex to change safely; edit its Markdown directly.');
    expect(await x.disabledItems()).toHaveLength(6);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2_SHOTS, 'edit-table-refused-ragged.png') });
    await x.item('Insert row below').focus();
    await page.keyboard.press('Enter');
    await expect(x.status).toHaveText(/too complex/);
    expect(await t.markdown()).toBe(ragged);
    expect(await dirtyNow(t)).toBe(true);
    // Several cursors: refused, every selection kept.
    const one = ragged.indexOf('| Ada') + 2;
    const two = ragged.indexOf('| Bo') + 2;
    await selectSource(page, [[one, one], [two + 1, two]], 1);
    await x.pick('Delete row');
    await expect(x.status).toHaveText('Table rows and columns change with one cursor only.');
    expect(await t.markdown()).toBe(ragged);
    expect(await selectionNow(page)).toEqual({ main: 1, ranges: [[one, one], [two + 1, two]] });

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2 F: at desktop, 390px, 320px and short viewports the table form and Edit table menu stay reachable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Table Layout Page', content: WP03B2_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const form = t.dialog.getByRole('dialog', { name: 'Insert table' });
    const toolbarFits = () => t.toolbar.evaluate((toolbar) => {
      const box = toolbar.getBoundingClientRect();
      return {
        out: [...toolbar.querySelectorAll('.notes-cm-button')].filter((button) => {
          const b = button.getBoundingClientRect();
          return b.width === 0 || b.left < box.left - 0.5 || b.right > box.right + 0.5 || b.bottom > box.bottom + 0.5;
        }).length,
        // No horizontal scrolling: the toolbar wraps, never scrolls (its
        // tooltips' hidden boxes may reach past it, as before WP03B-2).
        scrolls: getComputedStyle(toolbar).overflowX !== 'visible' && toolbar.scrollWidth > toolbar.clientWidth + 0.5,
        page: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    });
    // Every control of a popup lies in it and in the viewport.
    const reachable = (popup, selector) => popup.evaluate((node, query) => {
      const page = document.documentElement;
      const controls = [...node.querySelectorAll(query)];
      const out = controls.filter((control) => {
        control.scrollIntoView({ block: 'nearest' });
        const b = control.getBoundingClientRect();
        const m = node.getBoundingClientRect();
        return b.width === 0 || b.left < m.left - 0.5 || b.right > m.right + 0.5 || b.top < m.top - 0.5 || b.bottom > m.bottom + 0.5
          || b.left < -0.5 || b.right > page.clientWidth + 0.5 || b.top < 0 || b.bottom > page.clientHeight + 0.5;
      }).length;
      return { controls: controls.length, out };
    }, selector);
    for (const [name, viewport] of [
      ['desktop', { width: 1280, height: 800 }],
      ['390', { width: 390, height: 760 }],
      ['320', { width: 320, height: 640 }],
      ['short', { width: 1024, height: 420 }],
    ]) {
      await page.setViewportSize(viewport);
      await x.caretAt('| Ada', 2);
      expect(await toolbarFits(), name).toEqual({ out: 0, scrolls: false, page: 0 });
      // Insert table: both fields, the note and Insert.
      await t.tool('Insert table').scrollIntoViewIfNeeded();
      await t.tool('Insert table').click();
      await expect(form).toBeVisible();
      expect(await reachable(form, 'input, button, .notes-cm-size-hint'), name).toEqual({ controls: 4, out: 0 });
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B2_SHOTS, `layout-insert-table-${name}.png`) });
      await page.keyboard.press('Escape');
      await expect(form).toBeHidden();
      // Edit table: all six edits.
      await x.caretAt('| Ada', 2);
      await t.tool('Edit table').scrollIntoViewIfNeeded();
      await t.tool('Edit table').click();
      await expect(x.menu).toBeVisible();
      expect(await reachable(x.menu, '[role="menuitem"]'), name).toEqual({ controls: 6, out: 0 });
      await page.keyboard.press('End');
      await expect(x.item('Delete column')).toBeFocused();
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(WP03B2_SHOTS, `layout-edit-table-${name}.png`) });
      await page.keyboard.press('Escape');
      await expect(x.menu).toBeHidden();
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    expect(await t.markdown()).toBe(WP03B2_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2 G: row and column edits save as exact LF Markdown and reopen as saved, clean', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Table Save Page', content: WP03B2_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const NOTE = WP03B2_NOTE;
    // Edits that cancel out leave the note clean.
    await x.caretAt('Lead', 1);
    await x.pick('Insert column right');
    expect(await dirtyNow(t)).toBe(true);
    await t.tool('Undo').click();
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    // A row below Ada, a column right of Name, a row above `keep`, then Notes deleted.
    await x.caretAt('| Ada', 2);
    await x.pick('Insert row below');
    await page.keyboard.type('Cy');
    await x.caretAt('| Name', 2);
    await x.pick('Insert column right');
    await page.keyboard.type('Id');
    await x.caretAt('keep', 0);
    await x.pick('Insert row above');
    await x.caretAt('| Notes', 2);
    await x.pick('Delete column');
    const expected = [
      'Intro line  ',
      'with a hard break.',
      '',
      '| Name | Id  | Role |',
      '| :--- | --- | :---: |',
      '| Ada |   | Lead |',
      '| Cy  |   |   |',
      '| Bo |   | `a\\|b` |',
      '',
      'Between the tables.',
      '',
      '| Other |',
      '| ----- |',
      '|   |',
      '| keep |',
      '',
      '```',
      '| not | a table |',
      '| --- | --- |',
      '```',
      '',
      'Outro',
    ].join('\n');
    await expect.poll(t.markdown).toBe(expected);
    expect(await dirtyNow(t)).toBe(true);
    expect(wp03b2Tables(expected)).toEqual([
      [['Name', 'Id', 'Role'], ['Ada', '', 'Lead'], ['Cy', '', ''], ['Bo', '', '<code>a|b</code>']],
      [['Other'], [''], ['keep']],
    ]);
    expect(t.log.posts).toHaveLength(0);
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    const saved = t.saved(note).content;
    expect(saved).toBe(expected);
    expect(saved).not.toContain('\r');
    expect(saved).toContain('Intro line  \nwith a hard break.');
    await t.kept();
    // Reopened: the same Markdown, clean.
    await t.open(note);
    await expect.poll(t.markdown).toBe(expected);
    expect(await dirtyNow(t)).toBe(false);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-2-F1: targeted table corrections. A rerun may keep the reviewed
// screenshots by writing its own elsewhere.
const WP03B2F1_SHOTS = process.env.NOTES_WP03B2F1_SHOTS
  ? path.resolve(process.env.NOTES_WP03B2F1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-2-f1/', import.meta.url));
// The source's selection or text changed as another part of the page would
// change it, leaving focus where it is (an open menu keeps it).
const dispatchQuietly = (page, spec) => page.evaluate(({ cursor, insert }) => {
  const view = document.querySelector('#content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const EditorSelection = view.state.selection.constructor;
  view.dispatch({
    ...(insert ? { changes: { from: insert.at, insert: insert.text } } : {}),
    ...(cursor === undefined ? {} : { selection: EditorSelection.create([EditorSelection.cursor(cursor)]) }),
  });
}, spec);
const WP03B2F1_TWO = ['| A | B |', '| --- | --- |', '| x | y |', '', '| C | D |', '| --- | --- |', '| z | q |'].join('\n');
const WP03B2F1_STALE = 'The note or cursor changed since Edit table opened; open it again.';

test('WP03B-2-F1 A: a table inserted inside a paragraph goes after the whole paragraph, its rendering unchanged', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2F1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const source = '**Alpha\nBeta**';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Paragraph Table Page', content: source, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const form = t.dialog.getByRole('dialog', { name: 'Insert table' });
    const table = wp03b2Table(1, 1);
    const insertAt = async (at) => {
      await selectSource(page, [[at, at]]);
      await t.tool('Insert table').click();
      await form.getByLabel('Columns').fill('1');
      await form.getByLabel('Rows').fill('1');
      await form.getByRole('button', { name: 'Insert', exact: true }).click();
      await expect(form).toBeHidden();
    };
    // A1: the caret at offset 7, at the end of the bold span's first line.
    await insertAt(7);
    const bold = `**Alpha\nBeta**\n\n${table}`;
    await expect.poll(t.markdown).toBe(bold);
    expect(renderMarkdown(source)).toBe('<p><strong>Alpha<br />\nBeta</strong></p>\n');
    expect(renderMarkdown(bold)).toMatch(/^<p><strong>Alpha<br \/>\nBeta<\/strong><\/p>\n<table>[\s\S]*<\/table>\n$/);
    expect(renderMarkdown(bold)).not.toContain('**');
    const start = bold.indexOf('| Column 1') + 2;
    expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[start, start + 'Column 1'.length]] });
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(true);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2F1_SHOTS, 'table-after-bold-paragraph.png') });
    // One Undo step, exact; Redo exact.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(bold);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);

    // A2: a hard break, from its first line and from inside its trailing spaces.
    for (const at of [3, 6]) {
      await t.dialog.locator('#note-form').evaluate((noteForm, value) => noteForm.__creatorCrateNotesEditor.resetMarkdown(value), 'Alpha  \nBeta');
      await insertAt(at);
      const hard = `Alpha  \nBeta\n\n${table}`;
      await expect.poll(t.markdown).toBe(hard);
      expect(renderMarkdown(hard)).toMatch(/^<p>Alpha<br \/>\nBeta<\/p>\n<table>/);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe('Alpha  \nBeta');
    }
    // Middle line of a three-line paragraph followed by a heading.
    await t.dialog.locator('#note-form').evaluate((noteForm, value) => noteForm.__creatorCrateNotesEditor.resetMarkdown(value), 'one\n*two\nthree*\n# Next');
    await insertAt('one\n*tw'.length);
    const middle = `one\n*two\nthree*\n\n${table}\n\n# Next`;
    await expect.poll(t.markdown).toBe(middle);
    expect(renderMarkdown(middle)).toMatch(/^<p>one<br \/>\n<em>two<br \/>\nthree<\/em><\/p>\n<table>[\s\S]*<\/table>\n<h1>Next<\/h1>\n$/);

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2-F1 B: an open Edit table menu acts only on the cell it was opened on', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2F1_SHOTS, { recursive: true });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await withProject(page, async (t) => {
    const NOTE = WP03B2F1_TWO;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Stale Menu Page', content: NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const menuNote = x.menu.locator('.notes-cm-menu-note');
    // A closed menu's item, as a stale event would reach it (role queries skip hidden menus).
    const closedItem = (name) => t.dialog.locator('.notes-cm-popup--table .notes-cm-menu-item').filter({ hasText: new RegExp(`^${name}$`) });
    const openAt = async (at) => {
      await selectSource(page, [[at, at]]);
      await t.tool('Edit table').click();
      await expect(x.menu).toBeVisible();
    };
    // Nothing changed by the menu: the source, selection, history and clean state as given.
    const unchanged = async (source, cursor, { dirty = false, undo = false } = {}) => {
      await expect(x.status).toHaveText(WP03B2F1_STALE);
      expect(await t.markdown()).toBe(source);
      expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[cursor, cursor]] });
      expect(await dirtyNow(t)).toBe(dirty);
      if (undo) await expect(t.tool('Undo')).toBeEnabled();
      else await expect(t.tool('Undo')).toBeDisabled();
      await expect(x.menu).toBeHidden();
      await expect(t.editor).toBeFocused();
    };

    // The exact report: Delete row unavailable in the first table's header,
    // the cursor moved into the second table's only data row, then Enter.
    expect(NOTE.indexOf('z')).toBe(61);
    await openAt(2);
    expect(await x.disabledItems()).toEqual(['Insert row above', 'Delete row']);
    await x.item('Delete row').focus();
    await dispatchQuietly(page, { cursor: 61 });
    await expect(x.item('Delete row')).toBeFocused();
    await expect(x.menu).toBeVisible();
    // The menu says it no longer applies: every edit unavailable.
    await expect(menuNote).toHaveText(WP03B2F1_STALE);
    expect(await x.disabledItems()).toHaveLength(6);
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2F1_SHOTS, 'edit-table-menu-stale.png') });
    await page.keyboard.press('Enter');
    await unchanged(NOTE, 61);
    // Opened again there: fresh availability, and Delete row deletes that row.
    await t.tool('Edit table').click();
    await expect(x.menu).toBeVisible();
    await expect(menuNote).toBeHidden();
    expect(await x.disabledItems()).toEqual([]);
    await x.item('Delete row').click();
    const second = NOTE.replace('\n| z | q |', '');
    await expect.poll(t.markdown).toBe(second);
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(second);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);

    // An available edit, the cursor moved to the other table: pointer and keyboard.
    const xAt = NOTE.indexOf('x');
    for (const how of ['pointer', 'keyboard']) {
      await openAt(xAt);
      expect(await x.disabledItems()).toEqual([]);
      await x.item('Delete row').focus();
      await dispatchQuietly(page, { cursor: 61 });
      // A real pointer press, though the item is now marked unavailable.
      if (how === 'pointer') await x.item('Delete row').click({ force: true });
      else await page.keyboard.press('Enter');
      await unchanged(NOTE, 61);
    }
    // Another column, another row of the same table; outside any table.
    for (const [moveTo, edit] of [[NOTE.indexOf('y'), 'Delete column'], [NOTE.indexOf('A'), 'Insert column right'], [NOTE.indexOf('\n\n') + 1, 'Delete row']]) {
      await openAt(xAt);
      await x.item(edit).focus();
      await dispatchQuietly(page, { cursor: moveTo });
      await page.keyboard.press('Enter');
      await unchanged(NOTE, moveTo);
    }
    // The document changed while the menu was open: only that change stays.
    await openAt(xAt);
    await x.item('Delete row').focus();
    await dispatchQuietly(page, { insert: { at: NOTE.length, text: '\n\nAfter' }, cursor: xAt });
    const typed = `${NOTE}\n\nAfter`;
    await page.keyboard.press('Enter');
    await unchanged(typed, xAt, { dirty: true, undo: true });
    // Undo while it is open (the toolbar's own Undo, as another control
    // would): the menu closes; its edit, chosen, still changes nothing.
    await openAt(xAt);
    await t.tool('Undo').evaluate((button) => button.click());
    await expect.poll(t.markdown).toBe(NOTE);
    await expect(x.menu).toBeHidden();
    await closedItem('Delete row').evaluate((entry) => entry.click());
    await expect(x.status).toHaveText(WP03B2F1_STALE);
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    // Redo likewise.
    await openAt(xAt);
    await t.tool('Redo').evaluate((button) => button.click());
    await expect.poll(t.markdown).toBe(typed);
    await closedItem('Delete row').evaluate((entry) => entry.click());
    await expect(x.status).toHaveText(WP03B2F1_STALE);
    expect(await t.markdown()).toBe(typed);
    // A new start (resetMarkdown) closes it; its edit then changes nothing.
    await openAt(xAt);
    await t.dialog.locator('#note-form').evaluate((noteForm, value) => noteForm.__creatorCrateNotesEditor.resetMarkdown(value), NOTE);
    await expect(x.menu).toBeHidden();
    await closedItem('Delete row').evaluate((entry) => entry.click());
    await expect(x.status).toHaveText(WP03B2F1_STALE);
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();

    // Unchanged: the edit applies as it always did, as one Undo step.
    await openAt(xAt);
    await page.keyboard.press('End');
    await expect(x.item('Delete column')).toBeFocused();
    await page.keyboard.press('Enter');
    const narrower = NOTE.replace('| A | B |', '| B |').replace('| --- | --- |\n| x | y |', '| --- |\n| y |');
    await expect.poll(t.markdown).toBe(narrower);
    expect(wp03b2Tables(narrower)).toEqual([[['B'], ['y']], [['C', 'D'], ['z', 'q']]]);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    expect(t.log.posts).toHaveLength(0);
    expect(errors).toEqual([]);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2-F1 C–D: unframed two-column deletion and header indentation targeting in the Edit table menu', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const bare = 'A | B\n:--- | ---:\nx | y';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Unframed Table Page', content: bare, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const reset = (value) => t.dialog.locator('#note-form').evaluate((noteForm, text) => noteForm.__creatorCrateNotesEditor.resetMarkdown(text), value);
    // C: delete A, then B; exact source, caret, Undo and Redo.
    for (const [at, result, caretText] of [
      [0, '| B|\n| ---:|\n| y|', 'B'],
      [bare.indexOf('y'), '|A |\n|:--- |\n|x |', 'x'],
    ]) {
      await reset(bare);
      await selectSource(page, [[at, at]]);
      await x.pick('Delete column');
      await expect.poll(t.markdown).toBe(result);
      expect(wp03b2Tables(result)).toHaveLength(1);
      expect(wp03b2Tables(result)[0].every((cells) => cells.length === 1)).toBe(true);
      const caret = result.indexOf(caretText);
      expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
      expect(await dirtyNow(t)).toBe(true);
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(bare);
      expect(await dirtyNow(t)).toBe(false);
      await page.keyboard.press('Control+y');
      await expect.poll(t.markdown).toBe(result);
      // One column left: never deleted.
      await t.tool('Edit table').click();
      expect(await x.disabledItems()).toContain('Delete column');
      await page.keyboard.press('Escape');
    }
    expect(wp03b2Tables('| B|\n| ---:|\n| y|')).toEqual([[['B'], ['y']]]);
    expect(wp03b2Tables('|A |\n|:--- |\n|x |')).toEqual([[['A'], ['x']]]);

    // D: in the indented header's indentation, the trigger and the edit agree.
    const indented = '   | A | B |\n   | --- | --- |\n   | x | y |';
    for (const at of [0, 2, 3]) {
      await reset(indented);
      await selectSource(page, [[at, at]]);
      await expect(t.tool('Edit table')).toBeEnabled();
      await t.tool('Edit table').click();
      expect(await x.disabledItems()).toEqual(['Insert row above', 'Delete row']);
      await x.item('Insert column left').click();
      const wider = '   |   | A | B |\n   | --- | --- | --- |\n   |   | x | y |';
      await expect.poll(t.markdown).toBe(wider);
      expect(wp03b2Tables(wider)[0]).toEqual([['', 'A', 'B'], ['', 'x', 'y']]);
      const caret = wider.indexOf('|   | A') + 2;
      expect(await selectionNow(page)).toEqual({ main: 0, ranges: [[caret, caret]] });
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(indented);
    }
    // Before the header's line: not the table.
    await reset(`Intro\n${'\n'}${indented}`);
    await selectSource(page, [[6, 6]]);
    await expect(t.tool('Edit table')).toBeDisabled();
    await selectSource(page, [[5, 5]]);
    await expect(t.tool('Edit table')).toBeDisabled();
    await selectSource(page, [[8, 8]]);
    await expect(t.tool('Edit table')).toBeEnabled();
    // Four spaces: indented code.
    await reset('    | A | B |\n    | --- | --- |');
    await selectSource(page, [[2, 2]]);
    await expect(t.tool('Edit table')).toBeDisabled();

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2-F1 E–F: the Insert table help fits its compact strip, and a focused menu item shows all of its ring', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2F1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Table Focus Page', content: WP03B2_NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    // The focused item's ring (outline) and where it may be seen: the viewport
    // cut by every ancestor that clips (the menu's own scroller, the dialog).
    const ringFacts = () => page.evaluate(() => {
      const item = document.activeElement;
      const style = getComputedStyle(item);
      const reach = parseFloat(style.outlineOffset) + parseFloat(style.outlineWidth);
      const box = item.getBoundingClientRect();
      const ring = { top: box.top - reach, bottom: box.bottom + reach, left: box.left - reach, right: box.right + reach };
      let view = { top: 0, left: 0, bottom: document.documentElement.clientHeight, right: document.documentElement.clientWidth };
      for (let node = item.parentElement; node; node = node.parentElement ?? node.getRootNode().host) {
        const s = getComputedStyle(node);
        if (s.overflowX === 'visible' && s.overflowY === 'visible') continue;
        const b = node.getBoundingClientRect();
        const top = b.top + node.clientTop;
        const left = b.left + node.clientLeft;
        view = {
          top: Math.max(view.top, top), left: Math.max(view.left, left),
          bottom: Math.min(view.bottom, top + node.clientHeight), right: Math.min(view.right, left + node.clientWidth),
        };
      }
      return {
        name: item.textContent,
        style: style.outlineStyle,
        width: parseFloat(style.outlineWidth),
        visible: ring.top >= view.top - 0.01 && ring.bottom <= view.bottom + 0.01
          && ring.left >= view.left - 0.01 && ring.right <= view.right + 0.01,
        ring,
        view,
      };
    });
    const expectRing = async (name, label) => {
      await expect(x.item(name)).toBeFocused();
      const f = await ringFacts();
      expect(f.name, label).toBe(name);
      expect(f.style, label).toBe('solid');
      expect(f.width, label).toBe(2);
      expect(f.visible, `${label} ${JSON.stringify(f)}`).toBe(true);
    };
    for (const [name, viewport] of [
      ['short', { width: 1024, height: 420 }],
      ['desktop', { width: 1280, height: 800 }],
      ['390', { width: 390, height: 760 }],
      ['320', { width: 320, height: 640 }],
    ]) {
      await page.setViewportSize(viewport);
      await x.caretAt('| Ada', 2);
      await t.tool('Edit table').scrollIntoViewIfNeeded();
      // From the keyboard, so the ring is the focus-visible one.
      await t.tool('Edit table').focus();
      await page.keyboard.press('ArrowDown');
      await expect(x.menu).toBeVisible();
      await page.keyboard.press('End');
      await expectRing('Delete column', `${name} End`);
      if (name === 'short') {
        await page.mouse.move(0, 0);
        await page.screenshot({ path: path.join(WP03B2F1_SHOTS, 'edit-table-focus-ring-short.png') });
      }
      await page.keyboard.press('Home');
      await expectRing('Insert row above', `${name} Home`);
      const order = ['Insert row above', 'Insert row below', 'Delete row', 'Insert column left', 'Insert column right', 'Delete column'];
      for (const each of order.slice(1)) {
        await page.keyboard.press('ArrowDown');
        await expectRing(each, `${name} ArrowDown`);
      }
      for (const each of order.slice(0, -1).reverse()) {
        await page.keyboard.press('ArrowUp');
        await expectRing(each, `${name} ArrowUp`);
      }
      await page.keyboard.press('Escape');
      await expect(x.menu).toBeHidden();
    }

    // E: the Insert table help, compact at desktop, narrow at 390 and 320.
    // WP03B-2-F2: only 145px (desktop widths) and 215px (390px) are approved
    // caps; at 320px the height is recorded, never capped, and its guidance
    // must be wholly shown, unclipped and readable.
    const help = t.dialog.locator('.notes-cm-help');
    await page.setViewportSize({ width: 1280, height: 900 });
    await help.locator('.notes-cm-help-toggle').click();
    const measured = [];
    for (const [name, viewport, limit] of [['desktop', { width: 1280, height: 900 }, 145], ['900', { width: 900, height: 800 }, 145], ['390', { width: 390, height: 844 }, 215], ['320', { width: 320, height: 640 }, null]]) {
      await page.setViewportSize(viewport);
      await t.tool('Insert table').hover();
      const current = help.locator('.notes-cm-help-topic[data-current]');
      await expect(current).toHaveAttribute('data-topic', 'table');
      await expect(current.locator('.notes-cm-help-description')).toHaveText('1–10 columns, 1–20 data rows; on a blank line or after a paragraph, heading or table. In a table, use Edit table.');
      const f = await help.evaluate((strip) => ({
        height: strip.getBoundingClientRect().height,
        font: getComputedStyle(strip.querySelector('.notes-cm-help-topic[data-current] .notes-cm-help-description')).fontSize,
        lines: (() => {
          const d = strip.querySelector('.notes-cm-help-topic[data-current] .notes-cm-help-description');
          return Math.round(d.getBoundingClientRect().height / parseFloat(getComputedStyle(d).lineHeight));
        })(),
        width: strip.querySelector('.notes-cm-help-topic[data-current] .notes-cm-help-description').getBoundingClientRect().width,
        clipped: [...strip.querySelectorAll('.notes-cm-help-topic[data-current] p, .notes-cm-help-topic[data-current] .notes-cm-help-code')]
          .filter((node) => node.scrollWidth > node.clientWidth + 1 || node.scrollHeight > node.clientHeight + 1).length,
        // Every line of the current topic lies inside the strip and the
        // viewport's width, and is not hidden.
        hidden: (() => {
          const box = strip.getBoundingClientRect();
          return [...strip.querySelectorAll('.notes-cm-help-topic[data-current] p, .notes-cm-help-topic[data-current] .notes-cm-help-code')]
            .filter((node) => {
              const r = node.getBoundingClientRect();
              const s = getComputedStyle(node);
              return s.visibility !== 'visible' || s.display === 'none' || r.width <= 0 || r.height <= 0
                || r.top < box.top - 0.5 || r.bottom > box.bottom + 0.5 || r.left < box.left - 0.5 || r.right > box.right + 0.5
                || r.left < -0.5 || r.right > document.documentElement.clientWidth + 0.5;
            }).length;
        })(),
      }));
      console.log(`WP03B-2-F1 E ${name}: table help ${f.height.toFixed(2)}px (${limit === null ? 'recorded, no approved cap' : `limit ${limit}`}), description ${f.font}, ${f.lines} lines in ${f.width.toFixed(0)}px`);
      measured.push([name, f, limit]);
      if (name === 'desktop' || name === '320') {
        await page.screenshot({ path: path.join(WP03B2F1_SHOTS, `table-help-${name}.png`) });
      }
    }
    for (const [name, f, limit] of measured) {
      if (limit !== null) expect(f.height, name).toBeLessThanOrEqual(limit);
      expect(f.height, name).toBeGreaterThan(0);
      expect(f.clipped, name).toBe(0);
      expect(f.hidden, name).toBe(0);
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.mouse.move(0, 0);
    expect(await t.markdown()).toBe(WP03B2_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

// WP03B-2-F2: a dismissed Edit table menu holds no authority, and an empty
// cell kept after a trailing pipe alone gains its leading pipe. A rerun may
// keep reviewed screenshots by writing its own elsewhere.
const WP03B2F2_SHOTS = process.env.NOTES_WP03B2F2_SHOTS
  ? path.resolve(process.env.NOTES_WP03B2F2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-2-f2/', import.meta.url));

test('WP03B-2-F2 B: a dismissed Edit table menu’s items change nothing; a menu opened again acts afresh', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2F2_SHOTS, { recursive: true });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    const NOTE = WP03B2F1_TWO;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Dismissed Menu Page', content: NOTE, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    const hiddenItem = (name) => t.dialog.locator('.notes-cm-popup--table .notes-cm-menu-item').filter({ hasText: new RegExp(`^${name}$`) });
    const xAt = NOTE.indexOf('x');
    expect(xAt).toBe(26);
    const withoutX = NOTE.replace('\n| x | y |', '');
    const openAt = async (at) => {
      await selectSource(page, [[at, at]]);
      await t.tool('Edit table').click();
      await expect(x.menu).toBeVisible();
      expect(await x.disabledItems()).toEqual([]);
    };
    // A stale activation of the hidden item: nothing changes.
    const staleDelete = async (label) => {
      await expect(x.menu, label).toBeHidden();
      await hiddenItem('Delete row').evaluate((entry) => entry.click());
      await expect(x.status, label).toHaveText(WP03B2F1_STALE);
      expect(await t.markdown(), label).toBe(NOTE);
      expect(await selectionNow(page), label).toEqual({ main: 0, ranges: [[xAt, xAt]] });
      expect(await dirtyNow(t), label).toBe(false);
      await expect(t.tool('Undo'), label).toBeDisabled();
      await expect(x.menu, label).toBeHidden();
    };

    // The exact report: caret before x, Edit table, Escape, the hidden Delete row .click().
    await openAt(xAt);
    await page.keyboard.press('Escape');
    await expect(t.tool('Edit table')).toBeFocused();
    await staleDelete('Escape');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2F2_SHOTS, 'dismissed-menu-stale-activation.png') });

    // An outside press (on the dialog's title, outside the menu).
    await openAt(xAt);
    const outside = await t.dialog.getByRole('heading').first().boundingBox();
    await page.mouse.click(outside.x + 2, outside.y + 2);
    await staleDelete('outside press');
    // Its own toggle.
    await openAt(xAt);
    await t.tool('Edit table').click();
    await staleDelete('toggle');
    // Another toolbar menu opening.
    await openAt(xAt);
    await t.tool('Heading').click();
    await expect(t.dialog.getByRole('menu', { name: 'Heading' })).toBeVisible();
    await expect(x.menu).toBeHidden();
    await page.keyboard.press('Escape');
    await expect(t.dialog.getByRole('menu', { name: 'Heading' })).toBeHidden();
    await staleDelete('another menu');

    // Opened again after a dismissal: fresh authority, pointer activation.
    await openAt(xAt);
    await page.keyboard.press('Escape');
    await openAt(xAt);
    await x.item('Delete row').click();
    await expect.poll(t.markdown).toBe(withoutX);
    expect(await dirtyNow(t)).toBe(true);
    await expect(t.editor).toBeFocused();
    // The same activation again, its menu consumed and closed: nothing more.
    const afterOne = await selectionNow(page);
    await hiddenItem('Delete row').evaluate((entry) => entry.click());
    await expect(x.status).toHaveText(WP03B2F1_STALE);
    expect(await t.markdown()).toBe(withoutX);
    expect(await selectionNow(page)).toEqual(afterOne);
    // One Undo step back, exact; Redo exact.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(withoutX);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);

    // Keyboard activation, from the trigger's ArrowDown.
    await selectSource(page, [[xAt, xAt]]);
    await t.tool('Edit table').focus();
    await page.keyboard.press('ArrowDown');
    await expect(x.menu).toBeVisible();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    await expect(x.item('Delete row')).toBeFocused();
    await page.keyboard.press('Enter');
    await expect.poll(t.markdown).toBe(withoutX);
    await expect(t.editor).toBeFocused();
    await hiddenItem('Delete row').evaluate((entry) => entry.click());
    expect(await t.markdown()).toBe(withoutX);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();

    expect(t.log.posts).toHaveLength(0);
    expect(errors).toEqual([]);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-2-F2 C: Delete column keeps an empty header after a trailing pipe alone, framed, and a row can follow', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B2F2_SHOTS, { recursive: true });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await withProject(page, async (t) => {
    const source = 'A |   |\n:--- | ---: |\nx | y |';
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Empty Header Page', content: source, projectIds: [t.project.id] });
    await t.visit();
    await t.open(note);
    const x = wp03b2Tools(page, t);
    await selectSource(page, [[1, 1]]);
    await t.tool('Edit table').click();
    await expect(x.menu).toBeVisible();
    expect(await x.disabledItems()).toEqual(['Insert row above', 'Delete row']);
    await x.item('Delete column').click();
    await expect(x.menu).toBeHidden();
    const result = '|   |\n| ---: |\n| y |';
    await expect.poll(t.markdown).toBe(result);
    expect(wp03b2Tables(result)).toEqual([[[''], ['y']]]);
    expect(renderMarkdown(result).match(/<th>/g)).toHaveLength(1);
    expect(renderMarkdown(result).match(/<td>/g)).toHaveLength(1);
    const caret = await selectionNow(page);
    expect(caret.ranges).toHaveLength(1);
    expect(caret.ranges[0][0]).toBe(caret.ranges[0][1]);
    expect(caret.ranges[0][0]).toBeGreaterThan(0);
    expect(caret.ranges[0][0]).toBeLessThan(result.indexOf('\n'));
    await expect(t.editor).toBeFocused();
    expect(await dirtyNow(t)).toBe(true);
    await expect(x.status).toHaveText('');
    await page.mouse.move(0, 0);
    await t.dialog.screenshot({ path: path.join(WP03B2F2_SHOTS, 'empty-header-column-deleted.png') });
    // One column: never deleted.
    await t.tool('Edit table').click();
    expect(await x.disabledItems()).toContain('Delete column');
    await page.keyboard.press('Escape');

    // Insert row below from y, in the table it leaves.
    await selectSource(page, [[result.indexOf('y'), result.indexOf('y')]]);
    await x.pick('Insert row below');
    const grown = `${result}\n|   |`;
    await expect.poll(t.markdown).toBe(grown);
    expect(wp03b2Tables(grown)).toEqual([[[''], ['y'], ['']]]);
    // Undo, step by step, to the exact original; Redo exact.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(result);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(source);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.tool('Undo')).toBeDisabled();
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(result);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(grown);

    // A nonempty kept cell after a trailing pipe alone: as before.
    await t.dialog.locator('#note-form').evaluate((noteForm, value) => noteForm.__creatorCrateNotesEditor.resetMarkdown(value), 'A | B |\n--- | ---: |\n1 | 2 |');
    await selectSource(page, [[0, 0]]);
    await x.pick('Delete column');
    await expect.poll(t.markdown).toBe('B |\n---: |\n2 |');
    expect(wp03b2Tables('B |\n---: |\n2 |')).toEqual([[['B'], ['2']]]);

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(errors).toEqual([]);
    expect(await violations()).toEqual([]);
  });
});


// WP03B-3: Tab and Shift+Tab move between table cells (Tab in the last cell
// adds a row by Insert row below) and indent or outdent fenced code. A rerun
// may keep reviewed screenshots by writing its own elsewhere.
const WP03B3_SHOTS = process.env.NOTES_WP03B3_SHOTS
  ? path.resolve(process.env.NOTES_WP03B3_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp03b-3/', import.meta.url));
const WP03B3_NOTE = [
  'Intro line  ',
  'with a hard break.',
  '',
  '| Name | Role | Note |',
  '| :--- | :---: | ---: |',
  '| Ada | **Lead** | a \\| b |',
  '|  | `x` |   |',
  '| Bo | *Dev* | |',
  '',
  'Ragged rows:',
  '',
  '| A | B | C |',
  '| - | - | - |',
  '| 1 | 2',
  '| 3 |',
  '',
  '| Wide | Two |',
  '| ---- | --- |',
  '| a | b | c |',
  '',
  '| Only | Head |',
  '| :--- | ---: |',
  '',
  '```js title="demo"',
  'if (ready) {',
  '  run();',
  '',
  '\ttabbed();',
  '}',
  '```',
  '',
  'Tail\twith a tab',
].join('\n');
// The offset of `line` (1-based, its text) and `column` in the source.
const wp03b3At = (source, lineText, column) => {
  const all = source.split('\n');
  const index = all.indexOf(lineText);
  expect(index, lineText).toBeGreaterThanOrEqual(0);
  expect(all.lastIndexOf(lineText), lineText).toBe(index);
  return all.slice(0, index).reduce((sum, text) => sum + text.length + 1, 0) + column;
};
const wp03b3Facts = (page) => page.evaluate(() => {
  const host = document.querySelector('#content-editor');
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const { main } = view.state.selection;
  const scroller = view.scrollDOM.getBoundingClientRect();
  const caret = view.coordsAtPos(main.head);
  const active = document.activeElement;
  return {
    head: main.head,
    empty: main.empty,
    ranges: view.state.selection.ranges.length,
    source: view.hasFocus,
    // Where focus is when it is not the source.
    active: active === host ? 'host' : active?.getAttribute('aria-label') || active?.getAttribute('name') || active?.textContent?.trim().slice(0, 30) || active?.tagName,
    inToolbar: Boolean(active?.closest?.('.notes-cm-toolbar')),
    // Focus on a control before the source (the toolbar, then the help strip, come first).
    before: active !== host && Boolean(host.compareDocumentPosition(active) & Node.DOCUMENT_POSITION_PRECEDING),
    inDialog: Boolean(active?.closest?.('#note-edit-dialog')),
    visible: Boolean(caret) && caret.top >= scroller.top - 1 && caret.bottom <= scroller.bottom + 1,
  };
});
// Puts focus back in the source with a caret at `at`.
const wp03b3Caret = async (page, t, at) => {
  await t.editor.focus();
  await selectSource(page, [[at, at]]);
  await expect.poll(async () => (await wp03b3Facts(page)).source).toBe(true);
};

test('WP03B-3 A–C: Tab and Shift+Tab visit a table’s source cells, add a row from the last, and leave other tables alone', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B3_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    const NOTE = WP03B3_NOTE;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Table Page', content: NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    const status = t.dialog.locator('.notes-cm-status');
    const undoButton = t.tool('Undo');

    // A: every source cell in order, the delimiter row skipped, nothing changed.
    const forward = [
      ['| Name | Role | Note |', 9], ['| Name | Role | Note |', 16],
      ['| Ada | **Lead** | a \\| b |', 2], ['| Ada | **Lead** | a \\| b |', 8], ['| Ada | **Lead** | a \\| b |', 19],
      ['|  | `x` |   |', 2], ['|  | `x` |   |', 5], ['|  | `x` |   |', 11],
      ['| Bo | *Dev* | |', 2], ['| Bo | *Dev* | |', 7], ['| Bo | *Dev* | |', 15],
    ].map(([line, column]) => wp03b3At(NOTE, line, column));
    const first = wp03b3At(NOTE, '| Name | Role | Note |', 2);
    await wp03b3Caret(page, t, first);
    for (const [index, expected] of forward.entries()) {
      await page.keyboard.press('Tab');
      const f = await wp03b3Facts(page);
      expect(f, `Tab ${index + 1}`).toMatchObject({ head: expected, empty: true, ranges: 1, source: true, visible: true });
    }
    expect(NOTE.slice(forward[4], forward[4] + 6)).toBe('a \\| b');
    expect(NOTE.slice(forward[3], forward[3] + 8)).toBe('**Lead**');
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();
    for (const expected of [...forward.slice(0, -1).reverse(), first]) {
      await page.keyboard.press('Shift+Tab');
      expect(await wp03b3Facts(page)).toMatchObject({ head: expected, source: true });
    }
    // Shift+Tab from the first header cell neither wraps nor adds a row: it
    // leaves the source for the toolbar, as from any other place.
    await page.keyboard.press('Shift+Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, before: true, inDialog: true });
    expect(await t.markdown()).toBe(NOTE);
    // From the delimiter row: forward to the first data cell, back to the last header cell.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| :--- | :---: | ---: |', 3));
    await page.keyboard.press('Tab');
    expect((await wp03b3Facts(page)).head).toBe(forward[2]);
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| :--- | :---: | ---: |', 3));
    await page.keyboard.press('Shift+Tab');
    expect((await wp03b3Facts(page)).head).toBe(forward[1]);
    expect(await t.markdown()).toBe(NOTE);
    await expect(undoButton).toBeDisabled();

    // An earlier edit stays dirty and undoable across moves.
    await wp03b3Caret(page, t, wp03b3At(NOTE, 'with a hard break.', 18));
    await page.keyboard.type('!');
    const typed = NOTE.replace('with a hard break.', 'with a hard break.!');
    await wp03b3Caret(page, t, wp03b3At(typed, '| Name | Role | Note |', 2));
    for (let i = 0; i < 4; i += 1) await page.keyboard.press('Tab');
    expect(await t.markdown()).toBe(typed);
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    // B: Tab from the last cell adds one empty row, its first cell the caret.
    await wp03b3Caret(page, t, forward.at(-1));
    await page.keyboard.press('Tab');
    const added = NOTE.replace('| Bo | *Dev* | |\n', '| Bo | *Dev* | |\n|   |   |   |\n');
    await expect.poll(t.markdown).toBe(added);
    expect(await wp03b3Facts(page)).toMatchObject({ head: wp03b3At(added, '| Bo | *Dev* | |', 17) + 2, source: true, visible: true });
    expect(await dirtyNow(t)).toBe(true);
    expect(wp03b3Tables(added)[0]).toEqual([['Name', 'Role', 'Note'], ['Ada', '<strong>Lead</strong>', 'a | b'], ['', '<code>x</code>', ''], ['Bo', '<em>Dev</em>', ''], ['', '', '']]);
    await page.mouse.move(0, 0);
    await page.screenshot({ path: path.join(WP03B3_SHOTS, 'table-tab-added-row.png') });
    // Tab goes on through the new row; Undo restores the source exactly, Redo the row.
    await page.keyboard.press('Tab');
    expect((await wp03b3Facts(page)).head).toBe(wp03b3At(added, '| Bo | *Dev* | |', 17) + 6);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(added);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);

    // A header-only table gains its first data row.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| Only | Head |', 9));
    await page.keyboard.press('Tab');
    const headed = NOTE.replace('| :--- | ---: |\n', '| :--- | ---: |\n|   |   |\n');
    await expect.poll(t.markdown).toBe(headed);
    expect((await wp03b3Facts(page)).head).toBe(wp03b3At(headed, '| :--- | ---: |', 16) + 2);
    expect(wp03b3Tables(headed)[3]).toEqual([['Only', 'Head'], ['', '']]);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // C: a short row's missing cells are skipped and never written.
    const ragged = [['| A | B | C |', 6], ['| A | B | C |', 10], ['| 1 | 2', 2], ['| 1 | 2', 6], ['| 3 |', 2]]
      .map(([line, column]) => wp03b3At(NOTE, line, column));
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| A | B | C |', 2));
    for (const expected of ragged) {
      await page.keyboard.press('Tab');
      expect((await wp03b3Facts(page)).head).toBe(expected);
    }
    for (const expected of [ragged[3], ragged[2], ragged[1]]) {
      await page.keyboard.press('Shift+Tab');
      expect((await wp03b3Facts(page)).head).toBe(expected);
    }
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    // A table the renderer reads differently (a row past the header's cells)
    // is no table to Tab: focus moves on, the source exact.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| a | b | c |', 2));
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| a | b | c |', 2));
    await page.keyboard.press('Shift+Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, before: true, inDialog: true });
    // Ordinary text: Tab leaves the source too.
    await wp03b3Caret(page, t, wp03b3At(NOTE, 'Ragged rows:', 3));
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(status).toHaveText('');

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});
const wp03b3Tables = (source) => [...renderMarkdown(source).matchAll(/<table>([\s\S]*?)<\/table>/g)]
  .map(([, body]) => [...body.matchAll(/<tr>([\s\S]*?)<\/tr>/g)]
    .map(([, row]) => [...row.matchAll(/<t[hd][^>]*>([\s\S]*?)<\/t[hd]>/g)].map(([, cell]) => cell)));

test('WP03B-3 B: at the row limit Tab adds nothing, says why and moves focus on; Ctrl+M makes Tab leave from any table', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const rows = Array.from({ length: 20 }, (_, index) => `| ${index + 1} | v |`);
    const NOTE = ['Limit:', '', '| N | V |', '| - | - |', ...rows, '', 'After'].join('\n');
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Limit Page', content: NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    const status = t.dialog.locator('.notes-cm-status');
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| 20 | v |', 7));
    await page.keyboard.press('Tab');
    await expect(status).toHaveText('A table can have at most 20 data rows here.');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    // Moves inside it still work, and Shift+Tab from the last cell goes back.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| 20 | v |', 7));
    await page.keyboard.press('Shift+Tab');
    expect((await wp03b3Facts(page)).head).toBe(wp03b3At(NOTE, '| 20 | v |', 2));

    // CodeMirror's Ctrl+M: Tab then leaves the source from a table cell, in
    // both directions; Ctrl+M again gives Tab back to the table.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| 5 | v |', 2));
    await page.keyboard.press('Control+m');
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| 5 | v |', 2));
    await page.keyboard.press('Shift+Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, before: true, inDialog: true });
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| 5 | v |', 2));
    await page.keyboard.press('Control+m');
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ head: wp03b3At(NOTE, '| 5 | v |', 6), source: true });
    expect(await t.markdown()).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(t.dialog).toBeVisible();
    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-3 D: Tab and Shift+Tab indent and outdent fenced code; Enter keeps a line’s tabs', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const NOTE = WP03B3_NOTE;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Code Page', content: NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    const undoButton = t.tool('Undo');
    // One line, caret mid-line: indented by two spaces, the caret kept on its text.
    const runAt = wp03b3At(NOTE, '  run();', 4);
    await wp03b3Caret(page, t, runAt);
    await page.keyboard.press('Tab');
    const once = NOTE.replace('  run();', '    run();');
    await expect.poll(t.markdown).toBe(once);
    expect(await wp03b3Facts(page)).toMatchObject({ head: runAt + 2, source: true });
    expect(await dirtyNow(t)).toBe(true);
    await page.keyboard.press('Shift+Tab');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Shift+Tab');
    await expect.poll(t.markdown).toBe(NOTE.replace('  run();', 'run();'));
    // Nothing left to outdent: Shift+Tab leaves the source, changing nothing.
    await page.keyboard.press('Shift+Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, before: true, inDialog: true });
    await expect.poll(t.markdown).toBe(NOTE.replace('  run();', 'run();'));
    await t.editor.focus();
    for (let i = 0; i < 3; i += 1) await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    // Several lines, selected upward with the keyboard: blank lines kept, a
    // tab line indented by a tab, the selection's direction kept.
    const from = wp03b3At(NOTE, 'if (ready) {', 0);
    const to = wp03b3At(NOTE, '}', 1);
    await t.editor.focus();
    await selectSource(page, [[to, from]]);
    await page.keyboard.press('Tab');
    const block = NOTE.replace('if (ready) {\n  run();\n\n\ttabbed();\n}', '  if (ready) {\n    run();\n\n\t\ttabbed();\n  }');
    await expect.poll(t.markdown).toBe(block);
    const selected = await selectionNow(page);
    expect(selected.ranges).toHaveLength(1);
    expect(selected.ranges[0][0]).toBeGreaterThan(selected.ranges[0][1]);
    await page.keyboard.press('Shift+Tab');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Tab');
    await expect.poll(t.markdown).toBe(block);
    // The fence, its language and metadata, and the text around are kept;
    // the renderer reads the same code block.
    expect(block).toContain('```js title="demo"\n');
    expect(block).toContain('\n```\n\nTail\twith a tab');
    expect(renderMarkdown(block)).toContain('language-js');
    // Undo and Redo, one step each.
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(block);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(block);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    // A selection reaching over the fence changes nothing; Tab moves on.
    await t.editor.focus();
    await selectSource(page, [[wp03b3At(NOTE, '```js title="demo"', 0), wp03b3At(NOTE, '  run();', 3)]]);
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    expect(await t.markdown()).toBe(NOTE);
    // On a fence line, likewise.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '```js title="demo"', 4));
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false });
    expect(await t.markdown()).toBe(NOTE);

    // Enter: a space-indented line keeps its spaces (CodeMirror's own); a
    // tab-indented line keeps its tab.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '  run();', 8));
    await page.keyboard.press('Enter');
    const spaced = NOTE.replace('  run();\n', '  run();\n  \n');
    await expect.poll(t.markdown).toBe(spaced);
    expect((await wp03b3Facts(page)).head).toBe(wp03b3At(NOTE, '  run();', 8) + 3);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await wp03b3Caret(page, t, wp03b3At(NOTE, '\ttabbed();', 10));
    await page.keyboard.press('Enter');
    await page.keyboard.type('next();');
    const tabbed = NOTE.replace('\ttabbed();\n', '\ttabbed();\n\tnext();\n');
    await expect.poll(t.markdown).toBe(tabbed);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

// WP03B-3-F1: Shift+Tab never outdents a code line into its block's closing
// fence (the renderer would end the block there); nothing changes then.
test('WP03B-3-F1: Shift+Tab refuses an outdent that would close a fenced block early, and still outdents safe lines', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const NOTE = [
      'Intro',
      '',
      '```',
      'alpha',
      '    ```',
      'omega',
      '```',
      '',
      '~~~',
      'beta',
      '    ~~~',
      'gamma',
      '~~~',
      '',
      '```js title="demo"',
      '    keep();',
      '    ````',
      '    last();',
      '```',
      '',
      '```',
      '      ```',
      '```',
      '',
      'Tail',
    ].join('\n');
    const REFUSED = 'Outdenting would make a code line close its block early, so nothing was outdented.';
    const blocks = (source) => (renderMarkdown(source).match(/<pre>/g) || []).length;
    // As written: four blocks, every fence-like line inside its block, Tail a paragraph.
    expect(blocks(NOTE)).toBe(4);
    expect(renderMarkdown(NOTE)).toContain('alpha\n    ```\nomega');
    expect(renderMarkdown(NOTE)).toContain('beta\n    ~~~\ngamma');
    expect(renderMarkdown(NOTE)).toContain('<p>Tail</p>');
    // Each refused outdent would have closed its block early.
    expect(renderMarkdown(NOTE.replace('\n    ```\nomega', '\n  ```\nomega'))).toContain('<p>omega</p>');
    expect(renderMarkdown(NOTE.replace('\n    ~~~\ngamma', '\n  ~~~\ngamma'))).toContain('<p>gamma</p>');
    expect(renderMarkdown(NOTE.replace('    keep();\n    ````\n    last();', '  keep();\n  ````\n  last();'))).not.toContain('<p>Tail</p>');

    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Fence Safety Page', content: NOTE, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    const status = t.dialog.locator('.notes-cm-status');
    const undoButton = t.tool('Undo');

    // A. The original reproduction, in a clean note: refused, focus moves on.
    const fenceAt = wp03b3At(NOTE, '    ```', 4);
    await wp03b3Caret(page, t, fenceAt);
    const caretOnly = await selectionNow(page);
    await page.keyboard.press('Shift+Tab');
    await expect(status).toHaveText(REFUSED);
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, before: true, inDialog: true });
    expect(await t.markdown()).toBe(NOTE);
    expect(await selectionNow(page)).toEqual(caretOnly);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    // F. No trap: Ctrl+M makes Tab leave from code, and back again; Tab still
    // indents the refused line afterwards, one Undo step.
    await wp03b3Caret(page, t, fenceAt);
    await page.keyboard.press('Control+m');
    await page.keyboard.press('Tab');
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    await wp03b3Caret(page, t, fenceAt);
    await page.keyboard.press('Control+m');
    await page.keyboard.press('Tab');
    await expect.poll(t.markdown).toBe(NOTE.replace('\n    ```\nomega', '\n      ```\nomega'));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    // B and E. The tilde variant, in a dirty draft: refused, the draft and
    // its earlier edit kept, that edit still one Undo step.
    await wp03b3Caret(page, t, wp03b3At(NOTE, 'Intro', 5));
    await page.keyboard.type('!');
    const draft = NOTE.replace('Intro', 'Intro!');
    await expect.poll(t.markdown).toBe(draft);
    expect(await dirtyNow(t)).toBe(true);
    const tildeAt = wp03b3At(draft, '    ~~~', 7);
    await wp03b3Caret(page, t, tildeAt);
    const tildeCaret = await selectionNow(page);
    await page.keyboard.press('Shift+Tab');
    await expect(status).toHaveText(REFUSED);
    expect(await wp03b3Facts(page)).toMatchObject({ source: false, inDialog: true });
    expect(await t.markdown()).toBe(draft);
    expect(await selectionNow(page)).toEqual(tildeCaret);
    expect(await dirtyNow(t)).toBe(true);

    // C. A selection over ordinary code and an unsafe line, made upward:
    // refused whole, the selection and its direction kept.
    const from = wp03b3At(draft, '    keep();', 0);
    const to = wp03b3At(draft, '    last();', 11);
    await t.editor.focus();
    await selectSource(page, [[to, from]]);
    const upward = await selectionNow(page);
    await page.keyboard.press('Shift+Tab');
    await expect(status).toHaveText(REFUSED);
    expect(await t.markdown()).toBe(draft);
    expect(await selectionNow(page)).toEqual(upward);
    expect(upward.ranges[0][0]).toBeGreaterThan(upward.ranges[0][1]);
    expect(await dirtyNow(t)).toBe(true);
    // The one intentional edit undoes in one step, leaving no history.
    await t.editor.focus();
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    // D. Safe: six columns become four, still inside its block, one step.
    await wp03b3Caret(page, t, wp03b3At(NOTE, '      ```', 6));
    await page.keyboard.press('Shift+Tab');
    const outdented = NOTE.replace('\n      ```\n', '\n    ```\n');
    await expect.poll(t.markdown).toBe(outdented);
    expect(await wp03b3Facts(page)).toMatchObject({ head: wp03b3At(NOTE, '      ```', 4), source: true });
    expect(blocks(outdented)).toBe(4);
    expect(renderMarkdown(outdented)).toContain('<code>    ```\n</code>');
    expect(renderMarkdown(outdented)).toContain('<p>Tail</p>');
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    await page.keyboard.press('Control+y');
    await expect.poll(t.markdown).toBe(outdented);
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await expect(undoButton).toBeDisabled();

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-3 E: Tab in the source leaves other controls’ keys alone, and a composing Tab is the input method’s', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const NOTE = WP03B3_NOTE;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Keys Page', content: NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    const lastCell = wp03b3At(NOTE, '| Bo | *Dev* | |', 15);
    const codeLine = wp03b3At(NOTE, '  run();', 2);

    // A formatting shortcut in a cell still formats; Tab then moves on.
    await t.editor.focus();
    const ada = wp03b3At(NOTE, '| Ada | **Lead** | a \\| b |', 2);
    await selectSource(page, [[ada, ada + 3]]);
    await page.keyboard.press('Control+b');
    const bold = NOTE.replace('| Ada |', '| **Ada** |');
    await expect.poll(t.markdown).toBe(bold);
    await page.keyboard.press('Tab');
    expect((await wp03b3Facts(page)).head).toBe(wp03b3At(bold, '| **Ada** | **Lead** | a \\| b |', 12));
    await page.keyboard.press('Control+z');
    await expect.poll(t.markdown).toBe(NOTE);

    // Find and Replace: Tab moves between its own fields, never a cell.
    await wp03b3Caret(page, t, lastCell);
    await page.keyboard.press('Control+f');
    const find = t.dialog.locator('#content-editor').locator('.cm-search [name="search"]');
    await expect(find).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(find).not.toBeFocused();
    expect(await t.markdown()).toBe(NOTE);
    expect((await wp03b3Facts(page)).head).toBe(lastCell);
    await page.keyboard.press('Shift+Tab');
    await expect(find).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(t.dialog.locator('#content-editor').locator('.cm-search')).toHaveCount(0);
    await expect(t.dialog).toBeVisible();

    // Go to Line: Tab from its entry goes to its own Go button.
    await wp03b3Caret(page, t, lastCell);
    await page.keyboard.press('Control+Alt+g');
    const line = t.dialog.locator('.cm-panel.cm-goto-line [name="line"]');
    await expect(line).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(line).not.toBeFocused();
    expect(await t.markdown()).toBe(NOTE);
    expect((await wp03b3Facts(page)).head).toBe(lastCell);
    await page.keyboard.press('Escape');
    await expect.poll(async () => (await wp03b3Facts(page)).source).toBe(true);
    await expect(t.dialog).toBeVisible();

    // The toolbar keeps its arrow keys; Tab from it goes on through the help
    // strip into the source, its caret where it was.
    await wp03b3Caret(page, t, lastCell);
    await t.tool('Bold').focus();
    await page.keyboard.press('ArrowRight');
    expect(await wp03b3Facts(page)).toMatchObject({ inToolbar: true, active: 'Italic' });
    let entered = false;
    for (let i = 0; i < 6 && !entered; i += 1) {
      await page.keyboard.press('Tab');
      entered = (await wp03b3Facts(page)).source;
    }
    expect(await wp03b3Facts(page)).toMatchObject({ source: true, head: lastCell });
    expect(await t.markdown()).toBe(NOTE);

    // The table size form: Tab moves between its own inputs.
    await wp03b3Caret(page, t, wp03b3At(NOTE, 'Ragged rows:', 12));
    await t.tool('Insert table').click();
    const columns = t.dialog.getByLabel('Columns');
    await expect(columns).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(t.dialog.getByLabel('Rows')).toBeFocused();
    await page.keyboard.press('Escape');
    expect(await t.markdown()).toBe(NOTE);

    // Dialog controls: Tab from the title field goes on to the next control.
    await t.title.focus();
    await page.keyboard.press('Tab');
    await expect(t.title).not.toBeFocused();
    expect(await t.markdown()).toBe(NOTE);

    // A composing Tab in the last cell or in code adds no row and indents
    // nothing: the only change is the input method's own text, where it was
    // composed (the browser commits it as focus moves).
    const cdp = await page.context().newCDPSession(page);
    await page.evaluate(() => {
      window.__tabs = [];
      document.addEventListener('keydown', (event) => {
        if (event.key === 'Tab') window.__tabs.push({ isComposing: event.isComposing, keyCode: event.keyCode, isTrusted: event.isTrusted });
      }, true);
    });
    for (const [name, at] of [['table', lastCell], ['code', codeLine]]) {
      await wp03b3Caret(page, t, at);
      await cdp.send('Input.imeSetComposition', { text: 'に', selectionStart: 1, selectionEnd: 1 });
      await page.keyboard.press('Tab');
      await page.waitForTimeout(150);
      expect(await page.evaluate(() => window.__tabs.at(-1)), name).toMatchObject({ isComposing: true, isTrusted: true });
      await cdp.send('Input.imeSetComposition', { text: '', selectionStart: 0, selectionEnd: 0 });
      await page.waitForTimeout(100);
      const source = await t.markdown();
      expect([NOTE, `${NOTE.slice(0, at)}に${NOTE.slice(at)}`], name).toContain(source);
      expect(source, name).not.toContain('|   |   |   |');
      console.log(`WP03B-3 E composing Tab (${name}): ${source === NOTE ? 'composition discarded' : 'composed text committed in place'}; no row, no indent`);
      await t.dialog.locator('#note-form').evaluate((form, value) => form.__creatorCrateNotesEditor.resetMarkdown(value), NOTE);
      await expect.poll(t.markdown, name).toBe(NOTE);
    }
    expect(await dirtyNow(t)).toBe(false);

    expect(t.log.posts).toHaveLength(0);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-3 F: Tab keys at desktop, 390px, 320px and a short viewport, with the Tab key help', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(WP03B3_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const NOTE = WP03B3_NOTE;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Layout Page', content: NOTE, projectIds: [t.project.id] });
    const h = help(t);
    const measured = [];
    for (const [name, viewport, limit] of [['desktop', { width: 1280, height: 900 }, 145], ['390', { width: 390, height: 844 }, 215],
      ['320', { width: 320, height: 640 }, null], ['short', { width: 1024, height: 420 }, 145]]) {
      await page.setViewportSize(viewport);
      await t.visit();
      await t.open(note);
      // Table cells, caret shown; the source keeps focus.
      await wp03b3Caret(page, t, wp03b3At(NOTE, '| Bo | *Dev* | |', 2));
      for (const expected of [7, 15]) {
        await page.keyboard.press('Tab');
        expect(await wp03b3Facts(page), `${name} cell`).toMatchObject({ head: wp03b3At(NOTE, '| Bo | *Dev* | |', expected), source: true, visible: true });
      }
      // Code: indented, caret shown.
      await wp03b3Caret(page, t, wp03b3At(NOTE, '  run();', 2));
      await page.keyboard.press('Tab');
      await expect.poll(t.markdown).toBe(NOTE.replace('  run();', '    run();'));
      expect(await wp03b3Facts(page), `${name} code`).toMatchObject({ source: true, visible: true });
      await page.keyboard.press('Control+z');
      await expect.poll(t.markdown).toBe(NOTE);
      // Leaving: from the first header cell, from code (Ctrl+M), from text.
      await wp03b3Caret(page, t, wp03b3At(NOTE, '| Name | Role | Note |', 2));
      await page.keyboard.press('Shift+Tab');
      expect(await wp03b3Facts(page), `${name} first cell`).toMatchObject({ source: false, before: true, inDialog: true });
      await wp03b3Caret(page, t, wp03b3At(NOTE, '  run();', 2));
      await page.keyboard.press('Control+m');
      await page.keyboard.press('Tab');
      expect(await wp03b3Facts(page), `${name} code leave`).toMatchObject({ source: false, inDialog: true });
      await wp03b3Caret(page, t, wp03b3At(NOTE, '  run();', 2));
      await page.keyboard.press('Control+m');
      await wp03b3Caret(page, t, wp03b3At(NOTE, 'Ragged rows:', 0));
      await page.keyboard.press('Tab');
      expect(await wp03b3Facts(page), `${name} text leave`).toMatchObject({ source: false, inDialog: true });
      // Save is reachable by Tab from there.
      let reached = false;
      for (let i = 0; i < 40 && !reached; i += 1) {
        reached = await t.save.evaluate((button) => button === document.activeElement);
        if (!reached) await page.keyboard.press('Tab');
      }
      expect(reached, `${name} Save by Tab`).toBe(true);
      expect(await t.markdown()).toBe(NOTE);

      // The Tab key help: whole, unclipped, within the approved caps.
      await h.expand();
      for (const topic of ['tabKey', 'tableEdit']) {
        await h.choose(topic);
        const f = await h.strip.evaluate((strip) => {
          const box = strip.getBoundingClientRect();
          const parts = [...strip.querySelectorAll('.notes-cm-help-topic[data-current] p, .notes-cm-help-topic[data-current] .notes-cm-help-code')];
          return {
            height: box.height,
            clipped: parts.filter((node) => node.scrollWidth > node.clientWidth + 1 || node.scrollHeight > node.clientHeight + 1).length,
            hidden: parts.filter((node) => {
              const r = node.getBoundingClientRect();
              return r.width <= 0 || r.height <= 0 || r.top < box.top - 0.5 || r.bottom > box.bottom + 0.5
                || r.left < -0.5 || r.right > document.documentElement.clientWidth + 0.5;
            }).length,
            text: strip.querySelector('.notes-cm-help-topic[data-current] .notes-cm-help-description').textContent,
          };
        });
        // Edit table's copy is unchanged here: its height is recorded only.
        const cap = topic === 'tabKey' ? limit : null;
        console.log(`WP03B-3 F ${name} ${topic}: help ${f.height.toFixed(2)}px (${cap === null ? 'recorded, no cap applied' : `limit ${cap}`})`);
        measured.push([`${name} ${topic}`, f, cap]);
        if (topic === 'tabKey') {
          expect(f.text).toContain('Tab in the last cell adds a row');
          expect(f.text).toContain('Ctrl+M');
          if (name === 'desktop' || name === '320') {
            await page.screenshot({ path: path.join(WP03B3_SHOTS, `tab-key-help-${name}.png`) });
          }
        }
      }
      await h.toggle.click();
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    for (const [name, f, limit] of measured) {
      if (limit !== null) expect(f.height, name).toBeLessThanOrEqual(limit);
      expect(f.clipped, name).toBe(0);
      expect(f.hidden, name).toBe(0);
    }
    expect(t.log.posts).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });
});

test('WP03B-3 G: a row added by Tab and indented code save as exact LF Markdown and reopen clean', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  await withProject(page, async (t) => {
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    const NOTE = WP03B3_NOTE;
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Tab Save Page', content: NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 1280, height: 900 });
    await t.visit();
    await t.open(note);
    await wp03b3Caret(page, t, wp03b3At(NOTE, '| Bo | *Dev* | |', 15));
    await page.keyboard.press('Tab');
    await page.keyboard.type('Cy');
    await page.keyboard.press('Tab');
    await page.keyboard.type('QA');
    const withRow = NOTE.replace('| Bo | *Dev* | |\n', '| Bo | *Dev* | |\n| Cy  | QA  |   |\n');
    await expect.poll(t.markdown).toBe(withRow);
    await t.editor.focus();
    await selectSource(page, [[wp03b3At(withRow, '  run();', 0), wp03b3At(withRow, '\ttabbed();', 3)]]);
    await page.keyboard.press('Tab');
    const expected = withRow.replace('  run();\n\n\ttabbed();', '    run();\n\n\t\ttabbed();');
    await expect.poll(t.markdown).toBe(expected);
    expect(await dirtyNow(t)).toBe(true);
    expect(wp03b3Tables(expected)[0].at(-1)).toEqual(['Cy', 'QA', '']);
    expect(t.log.posts).toHaveLength(0);
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    const saved = t.saved(note).content;
    expect(saved).toBe(expected);
    expect(saved).not.toContain('\r');
    expect(saved).toContain('Intro line  \nwith a hard break.');
    expect(saved).toContain('Tail\twith a tab');
    await t.kept();
    await t.open(note);
    await expect.poll(t.markdown).toBe(expected);
    expect(await dirtyNow(t)).toBe(false);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    expect(await violations()).toEqual([]);
  });
});

// ── M3-QA-F1: narrow-screen editor layout corrections ──
// E03: at 320px the hidden toolbar tooltips, each laid out centred over its
// control, reached past the toolbar's end; their boxes gave the dialog's
// scrolling body a sideways overflow that a horizontal wheel scrolled,
// clipping the start of the toolbar, help and source. E06: CodeMirror's Find
// panel opened inside the editor's fixed height, which open help had already
// reduced, leaving the source under a pixel high while typing still edited it.
const QAF1_SHOTS = process.env.NOTES_QAF1_SHOTS
  ? path.resolve(process.env.NOTES_QAF1_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-milestone-3-qa-f1/', import.meta.url));
const QAF1_LINES = Array.from({ length: 55 }, (_, i) => `Editing line ${String(i + 1).padStart(2, '0')} has ordinary Markdown text.`);
const QAF1_NOTE = QAF1_LINES.join('\n');
// The editor's minimum writing area (10rem), kept for the source itself.
const QAF1_FLOOR = 160;

// What of the source the writer can see and edit: the part of the source's
// scroller inside the dialog's body and the viewport, and whether the caret
// shows there with its own line drawn, uncovered, where it is (hit-tested).
const qaf1Source = (page) => page.evaluate(() => {
  const host = document.querySelector('#content-editor');
  const root = host.shadowRoot;
  const view = root.querySelector('.cm-content').cmTile.root.view;
  const body = host.closest('.app-dialog-body');
  const clip = (a, b) => ({ top: Math.max(a.top, b.top), bottom: Math.min(a.bottom, b.bottom), left: Math.max(a.left, b.left), right: Math.min(a.right, b.right) });
  const area = clip(clip(view.scrollDOM.getBoundingClientRect(), body.getBoundingClientRect()), { top: 0, left: 0, bottom: innerHeight, right: innerWidth });
  const { head } = view.state.selection.main;
  const caret = view.coordsAtPos(head);
  const caretVisible = Boolean(caret) && caret.top >= area.top - 0.5 && caret.bottom <= area.bottom + 0.5
    && caret.left >= area.left - 0.5 && caret.left <= area.right + 0.5;
  let shown = null;
  if (caretVisible) {
    const at = root.elementFromPoint(Math.min(area.right - 2, caret.left + 3), (caret.top + caret.bottom) / 2);
    shown = at?.closest?.('.cm-line')?.textContent ?? null;
  }
  const line = view.state.doc.lineAt(head);
  return {
    visibleHeight: Math.round(Math.max(0, area.bottom - area.top) * 10) / 10,
    scrollerHeight: view.scrollDOM.clientHeight,
    scrollTop: view.scrollDOM.scrollTop,
    line: line.number,
    lineText: line.text,
    focused: view.hasFocus,
    caretVisible,
    shown,
  };
});
// The source can be seen and edited at the caret: focused, its usable height
// kept, several lines of it in view, and the caret's own line drawn uncovered
// where the caret is.
const qaf1Usable = async (page, label) => {
  const facts = await qaf1Source(page);
  expect(facts.focused, label).toBe(true);
  expect(facts.scrollerHeight, label).toBeGreaterThanOrEqual(QAF1_FLOOR - 1);
  expect(facts.visibleHeight, label).toBeGreaterThanOrEqual(3 * 20);
  expect(facts.caretVisible, label).toBe(true);
  expect(facts.shown, label).toBe(facts.lineText);
  return facts;
};
const qaf1Panels = (t) => ({
  find: t.dialog.locator('#content-editor .cm-search'),
  search: t.dialog.locator('#content-editor .cm-search input[name="search"]'),
  replace: t.dialog.locator('#content-editor .cm-search input[name="replace"]'),
  goto: t.dialog.locator('#content-editor .cm-panel.cm-goto-line'),
});
// Go to line, through its toolbar control and CodeMirror's own panel.
const qaf1GoTo = async (page, t, line) => {
  await t.tool('Go to line').click();
  const field = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
  await expect(field).toBeVisible();
  await field.fill(String(line));
  await page.keyboard.press('Enter');
  await expect(field).toHaveCount(0);
  await expect.poll(async () => (await qaf1Source(page)).line).toBe(line);
};
// A control is reachable: within the viewport once scrolled to, and the
// topmost element at its centre.
const qaf1Reachable = (locator) => locator.evaluate((node) => {
  node.scrollIntoView({ block: 'nearest' });
  const box = node.getBoundingClientRect();
  const at = node.getRootNode().elementFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2);
  return box.width > 0 && box.left >= -0.5 && box.right <= innerWidth + 0.5 && box.top >= -0.5 && box.bottom <= innerHeight + 0.5
    && Boolean(at) && (at === node || node.contains(at));
});

test('M3-QA-F1 E03: at 320px a horizontal wheel never scrolls the editor sideways or clips its start; popups, menus and tooltips stay usable', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(QAF1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Narrow Table Page', content: WP03B2_NOTE, projectIds: [t.project.id] });
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await page.setViewportSize({ width: 320, height: 640 });
    await t.visit();
    await t.open(note);
    const h = help(t);
    const x = wp03b2Tools(page, t);
    // The editor's parts' left edges, the dialog body's sideways scrolling,
    // and how many of those parts' starts the body's clipping box cuts off.
    const layout = () => t.dialog.evaluate((dialog) => {
      const body = dialog.querySelector('.app-dialog-body');
      const inner = body.getBoundingClientRect().left + body.clientLeft;
      const host = dialog.querySelector('#content-editor');
      const parts = {
        toolbar: dialog.querySelector('.notes-cm-toolbar .notes-cm-button'),
        help: dialog.querySelector('.notes-cm-help-topic[data-current] .notes-cm-help-description') ?? dialog.querySelector('.notes-cm-help-toggle'),
        source: host.shadowRoot.querySelector('.cm-line'),
        editor: dialog.querySelector('.notes-editor--codemirror'),
      };
      return {
        scrollLeft: body.scrollLeft,
        overflow: Math.max(0, body.scrollWidth - body.clientWidth),
        lefts: Object.fromEntries(Object.entries(parts).map(([key, node]) => [key, Math.round(node.getBoundingClientRect().left * 10) / 10])),
        clipped: Object.values(parts).filter((node) => node.getBoundingClientRect().left < inner - 0.5).length,
        page: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    });
    const wheelOver = async (locator, deltaX) => {
      const box = await locator.boundingBox();
      await page.mouse.move(box.x + Math.min(20, box.width / 2), box.y + Math.min(6, box.height / 2));
      await page.mouse.wheel(deltaX, 0);
      // Let any scroll the wheel started finish.
      await page.waitForTimeout(250);
    };

    // The acceptance reproduction: caret in Ada's row, Insert table and Edit
    // table opened and dismissed, help expanded on Edit table.
    await x.caretAt('| Ada', 2);
    await t.tool('Insert table').click();
    const form = t.dialog.getByRole('dialog', { name: 'Insert table' });
    await expect(form).toBeVisible();
    expect(await qaf1Reachable(form.getByRole('button', { name: 'Insert' }))).toBe(true);
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E03-320-table-dimensions.png') });
    await page.keyboard.press('Escape');
    await expect(form).toBeHidden();
    await x.caretAt('| Ada', 2);
    await t.tool('Edit table').click();
    await expect(x.menu).toBeVisible();
    const items = await x.menu.getByRole('menuitem').all();
    expect(items).toHaveLength(6);
    for (const item of items) expect(await qaf1Reachable(item)).toBe(true);
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E03-320-edit-menu.png') });
    await page.keyboard.press('Escape');
    await expect(x.menu).toBeHidden();
    await h.expand();
    await h.choose('tableEdit');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Edit table');
    const before = await layout();
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E03-320-before-wheel.png') });
    expect(before).toMatchObject({ scrollLeft: 0, overflow: 0, clipped: 0, page: 0 });

    // A sideways wheel over the help text, the toolbar and the source moves nothing.
    const description = h.current.locator('.notes-cm-help-description');
    // (Only rightward: leftward, with nothing to scroll, is the browser's own
    // back-navigation gesture, before this correction as after it.)
    for (const [name, target] of [['help', description], ['toolbar', t.toolbar], ['source', t.editor]]) {
      await wheelOver(target, 430);
      expect(await layout(), name).toEqual(before);
    }
    await wheelOver(description, 430);
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E03-320-after-horizontal-wheel.png') });
    expect(await layout()).toEqual(before);

    // Tooltips still fade in, as before.
    await page.evaluate(() => document.documentElement.style.setProperty('--transition-fast', '2s'));
    const fading = (button) => button.evaluate((node) => document.getAnimations()
      .filter((animation) => animation.effect?.target === node && animation.effect.pseudoElement === '::after')
      .map((animation) => animation.transitionProperty).sort());
    await t.tool('Bold').hover();
    await expect.poll(() => fading(t.tool('Bold'))).toEqual(['opacity', 'transform']);
    await page.mouse.move(0, 0);
    await page.evaluate(() => document.documentElement.style.removeProperty('--transition-fast'));
    // Every control's tooltip shows, within the toolbar's width, and even
    // then a sideways wheel scrolls nothing.
    const names = await t.toolbar.locator('.notes-cm-button').evaluateAll((buttons) => buttons.map((button) => button.getAttribute('aria-label')));
    expect(names.length).toBeGreaterThanOrEqual(19);
    for (const name of names) {
      await t.tool(name).hover();
      await expect.poll(async () => (await tooltipFacts(t.tool(name))).opacity, name).toBe('1');
      expect(await t.toolbar.evaluate((toolbar) => toolbar.scrollWidth <= toolbar.clientWidth + 0.5), name).toBe(true);
      await wheelOver(t.tool(name), 430);
      const now = await layout();
      expect({ ...now, lefts: now.lefts }, name).toEqual({ ...before, lefts: before.lefts });
    }
    // Hidden tooltips take no room at all.
    await page.mouse.move(0, 0);
    await expect.poll(() => t.toolbar.evaluate((toolbar) => [...toolbar.querySelectorAll('.notes-cm-button')]
      .filter((button) => getComputedStyle(button, '::after').display !== 'none').length)).toBe(0);

    // The help's picker and Keep open stay within reach; the source wraps, so
    // none of it lies beyond its width.
    expect(await qaf1Reachable(h.trigger)).toBe(true);
    expect(await qaf1Reachable(h.keep)).toBe(true);
    expect(await t.dialog.locator('#content-editor').evaluate((host) => {
      const scroller = host.shadowRoot.querySelector('.cm-scroller');
      return scroller.scrollWidth <= scroller.clientWidth + 0.5;
    })).toBe(true);

    expect(await t.markdown()).toBe(WP03B2_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    await t.kept();
    await expect(t.dialog).toBeVisible();
    expect(await violations()).toEqual([]);
  });
});

test('M3-QA-F1 E06: at 320 x 640 with Markdown help and Find open, the source stays visible and editable; Save keeps exactly the typed text', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(QAF1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Long Editing Page', content: QAF1_NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 320, height: 640 });
    await t.visit();
    await t.open(note);
    const h = help(t);
    const p = qaf1Panels(t);
    const keepBefore = await h.keepInput.isChecked();

    // Line 20, then help expanded on the Tab key topic.
    await t.editor.click();
    await qaf1GoTo(page, t, 20);
    await h.expand();
    await h.choose('tabKey');
    await expect(h.current.locator('.notes-cm-help-name')).toHaveText('Tab key');

    // Find, while help stays open: a search for line 20.
    await t.tool('Find and replace').click();
    await expect(p.search).toBeFocused();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    // Typed, as the panel reads its query from the keys.
    await page.keyboard.type('Editing line 20');
    await page.keyboard.press('Enter');
    await expect.poll(async () => (await qaf1Source(page)).line).toBe(20);
    expect(await qaf1Reachable(p.search)).toBe(true);
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E06-320-combined-find-help.png') });

    // Back in the source, Home, then typing: the caret and the typed text
    // show on their own line, uncovered.
    await t.editor.focus();
    await page.keyboard.press('Home');
    await page.keyboard.type('QA ');
    const typedNote = QAF1_NOTE.replace('Editing line 20', 'QA Editing line 20');
    await expect.poll(t.markdown).toBe(typedNote);
    await expect.poll(async () => (await qaf1Source(page)).shown).toBe(`QA ${QAF1_LINES[19]}`);
    const typed = await qaf1Usable(page, 'typed');
    await expect(p.find).toBeVisible();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E06-320-combined-editing.png') });

    // The wheel over the source scrolls the source; Ctrl+End reveals the end,
    // where typing shows too.
    const point = await t.dialog.locator('#content-editor').evaluate((host) => {
      const box = host.shadowRoot.querySelector('.cm-scroller').getBoundingClientRect();
      return { x: box.left + box.width / 2, y: box.top + Math.min(box.height / 2, 40) };
    });
    await page.mouse.move(point.x, point.y);
    await page.mouse.wheel(0, 200);
    await expect.poll(async () => (await qaf1Source(page)).scrollTop).toBeGreaterThan(typed.scrollTop);
    await page.keyboard.press('Control+End');
    await expect.poll(async () => (await qaf1Source(page)).line).toBe(55);
    await expect.poll(async () => (await qaf1Source(page)).caretVisible).toBe(true);
    await page.keyboard.type(' End.');
    await expect.poll(async () => (await qaf1Source(page)).shown).toBe(`${QAF1_LINES[54]} End.`);
    await qaf1Usable(page, 'end');
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E06-320-scroll-and-caret.png') });

    // Find and Replace still work from their own fields.
    await p.search.focus();
    expect(await qaf1Reachable(p.search)).toBe(true);
    await page.keyboard.press('Control+a');
    await page.keyboard.type('End.');
    await page.keyboard.press('Enter');
    await p.replace.focus();
    expect(await qaf1Reachable(p.replace)).toBe(true);
    await page.keyboard.type('Stop.');
    await page.keyboard.press('Enter');
    await expect.poll(t.markdown).toBe(`${typedNote} Stop.`);
    // Help, Save and Close are reachable with both open.
    expect(await qaf1Reachable(h.trigger)).toBe(true);
    expect(await qaf1Reachable(t.save)).toBe(true);
    expect(await qaf1Reachable(t.close)).toBe(true);
    await expect(h.keep).toBeVisible();
    expect(await h.keepInput.isChecked()).toBe(keepBefore);

    // Undo restores the original source, clean, and visible where it changed.
    await t.editor.focus();
    for (let i = 0; i < 8 && (await t.markdown()) !== QAF1_NOTE; i += 1) {
      await page.keyboard.press('Control+z');
      await page.waitForTimeout(50);
    }
    await expect.poll(t.markdown).toBe(QAF1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    await qaf1Usable(page, 'undone');

    // One intended edit, saved and reopened exactly.
    await qaf1GoTo(page, t, 20);
    await page.keyboard.press('Home');
    await page.keyboard.type('QA ');
    await expect.poll(t.markdown).toBe(typedNote);
    await qaf1Usable(page, 'before save');
    expect(await dirtyNow(t)).toBe(true);
    expect(t.log.posts).toHaveLength(0);
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    expect(t.saved(note).content).toBe(typedNote);
    await t.kept();
    await t.open(note);
    await expect.poll(t.markdown).toBe(typedNote);
    expect(await dirtyNow(t)).toBe(false);
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    expect(t.log.posts).toHaveLength(1);
    expect(await violations()).toEqual([]);
  });
});

test('M3-QA-F1: help and Find opened, closed, changed and resized in any order never hide the source; panels and Keep open stay as chosen', async ({ page }) => {
  const violations = await collectPolicyViolations(page);
  fs.mkdirSync(QAF1_SHOTS, { recursive: true });
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Panels Page', content: QAF1_NOTE, projectIds: [t.project.id] });
    await page.setViewportSize({ width: 320, height: 640 });
    await t.visit();
    await t.open(note);
    const h = help(t);
    const p = qaf1Panels(t);
    const keepBefore = await h.keepInput.isChecked();
    // From the source's start, 29 visual lines down by keyboard; the source
    // must then be usable there.
    const editAt30 = async (label) => {
      await t.editor.focus();
      await page.keyboard.press('Control+Home');
      for (let i = 1; i < 30; i += 1) await page.keyboard.press('ArrowDown');
      await expect.poll(async () => (await qaf1Source(page)).caretVisible, label).toBe(true);
      return qaf1Usable(page, label);
    };
    const findOpen = async () => {
      await t.tool('Find and replace').click();
      await expect(p.find).toBeVisible();
    };
    const findClose = async () => {
      await p.search.focus();
      await page.keyboard.press('Escape');
      await expect(p.find).toHaveCount(0);
      await expect(t.dialog).toBeVisible();
    };
    const collapse = async () => {
      await h.toggle.click();
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'false');
    };

    // Help, then Find.
    await h.expand();
    await h.choose('tabKey');
    await findOpen();
    await editAt30('help then find');
    // Find closed and reopened, help still open.
    await findClose();
    await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
    await editAt30('find closed');
    await findOpen();
    await editAt30('find reopened');
    // Help collapsed and expanded repeatedly, Find staying open.
    for (let i = 0; i < 3; i += 1) {
      await collapse();
      await expect(p.find).toBeVisible();
      await editAt30(`collapsed ${i}`);
      await h.expand();
      await expect(p.find).toBeVisible();
      await editAt30(`expanded ${i}`);
    }
    // Find to Replace.
    await p.replace.focus();
    expect(await qaf1Reachable(p.replace)).toBe(true);
    await editAt30('replace field used');
    // Topics of different heights.
    for (const topic of ['general', 'tableEdit', 'bold', 'tabKey', 'codeBlock']) {
      await h.choose(topic);
      await expect(p.find).toBeVisible();
      await editAt30(`topic ${topic}`);
    }
    // Find first, then help.
    await collapse();
    await findClose();
    await findOpen();
    await h.expand();
    await editAt30('find then help');
    // Keep open, checked by the writer, stays checked; neither panel closes.
    await h.keep.check();
    await expect(h.keep).toBeChecked();
    await editAt30('keep open');
    await expect(h.keep).toBeChecked();
    await expect(p.find).toBeVisible();
    // Go to line beside them: its panel is reachable, and the source stays usable.
    await t.tool('Go to line').click();
    await expect(p.goto).toBeVisible();
    expect(await qaf1Reachable(p.goto.locator('input[name="line"]'))).toBe(true);
    await p.goto.locator('input[name="line"]').fill('42');
    await page.keyboard.press('Enter');
    await expect(p.goto).toHaveCount(0);
    await expect.poll(async () => (await qaf1Source(page)).line).toBe(42);
    await qaf1Usable(page, 'go to line');
    await page.screenshot({ path: path.join(QAF1_SHOTS, 'E06-320-lifecycle.png') });

    // Resized with both open.
    for (const [name, viewport] of [
      ['390', { width: 390, height: 640 }],
      ['320-short', { width: 320, height: 560 }],
      ['short', { width: 1024, height: 420 }],
      ['1280', { width: 1280, height: 900 }],
      ['320', { width: 320, height: 640 }],
    ]) {
      await page.setViewportSize(viewport);
      await expect(p.find).toBeVisible();
      await expect(h.toggle).toHaveAttribute('aria-expanded', 'true');
      await editAt30(`resized ${name}`);
      await page.mouse.move(0, 0);
      await page.screenshot({ path: path.join(QAF1_SHOTS, `E06-resized-${name}.png`) });
      expect(await qaf1Reachable(p.search), name).toBe(true);
      expect(await qaf1Reachable(t.save), name).toBe(true);
      expect(await qaf1Reachable(t.close), name).toBe(true);
    }

    // Nothing was typed: unchanged and clean, nothing sent, never closed or navigated.
    expect(await t.markdown()).toBe(QAF1_NOTE);
    expect(await dirtyNow(t)).toBe(false);
    expect(t.log.posts).toHaveLength(0);
    await t.kept();
    await expect(t.dialog).toBeVisible();
    await h.keep.uncheck();
    expect(await h.keepInput.isChecked()).toBe(keepBefore);
    expect(await violations()).toEqual([]);
  });
});

test('M3-QA-F1: without an open panel the editor keeps its accepted heights at desktop, 390px and short viewports', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.noteService.createNote({ chapterId: t.chapter.id, title: 'Heights Page', content: QAF1_NOTE, projectIds: [t.project.id] });
    await t.visit();
    const h = help(t);
    const p = qaf1Panels(t);
    const editorHeight = async () => (await editorFacts(t)).height;
    for (const [name, viewport] of [
      ['1280', { width: 1280, height: 900 }],
      ['390', { width: 390, height: 640 }],
      ['short', { width: 1024, height: 420 }],
    ]) {
      await page.setViewportSize(viewport);
      await t.open(note);
      // clamp(18rem, 62vh, 40rem), less the open help, to the 10rem floor.
      const base = Math.min(640, Math.max(288, 0.62 * viewport.height));
      expect(Math.abs((await editorHeight()) - base), name).toBeLessThan(1);
      await h.expand();
      const helpHeight = Number.parseFloat(await t.dialog.locator('.notes-editor--codemirror')
        .evaluate((node) => node.style.getPropertyValue('--notes-cm-help-height')));
      const expanded = Math.max(QAF1_FLOOR, base - helpHeight);
      await expect.poll(async () => Math.abs((await editorHeight()) - expanded), name).toBeLessThan(1);
      // An open Find panel adds to the floor only; the source keeps the rest.
      await t.tool('Find and replace').click();
      await expect(p.find).toBeVisible();
      const panel = await p.find.evaluate((node) => node.closest('.cm-panels').getBoundingClientRect().height);
      await expect.poll(async () => Math.abs((await editorHeight()) - Math.max(QAF1_FLOOR + panel, expanded)), name).toBeLessThan(1);
      expect((await qaf1Source(page)).scrollerHeight, name).toBeGreaterThanOrEqual(QAF1_FLOOR - 1);
      await p.search.focus();
      await page.keyboard.press('Escape');
      await expect(p.find).toHaveCount(0);
      await expect.poll(async () => Math.abs((await editorHeight()) - expanded), name).toBeLessThan(1);
      await t.close.click();
      await expect(t.dialog).toBeHidden();
    }
    expect(t.log.posts).toHaveLength(0);
  });
});
