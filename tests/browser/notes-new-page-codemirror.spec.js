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

// Notes Editor WP04A-2: Book Detail → New Page and Chapter Detail → New Page on
// the qualified CodeMirror editor, through the built client, the real dialog
// binder and the server's persistence. Exact strings throughout: what the
// browser sent, and what SQLite holds afterwards.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.NOTES_WP04A2_SHOTS
  ? path.resolve(process.env.NOTES_WP04A2_SHOTS)
  : fileURLToPath(new URL('../../test-results/notes-wp04a-2/screens/', import.meta.url));

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";
const NATIVE_REFUSAL = 'Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.';

const FIXTURES = {
  'leading and trailing blank lines': '\n\n\nStarts after blank lines\nEnds\n\n\n',
  'tabs and trailing spaces': '\tIndented\twith tabs   \nTrailing spaces   \n  \t  \n',
  'fenced code indentation': '```js\nfunction f() {\n\tif (x) {\n        return 1;   \n\t}\n}\n```\n',
  'unicode and HTML-like': '# Título — 日本語 🌸\n\nbefore\n\n<br>\nafter <br/> <span class="x">kept</span>\n<!-- note -->\n',
};
const esc = (value) => JSON.stringify(value);

const HOSTS = ['Book', 'Chapter'];

// The CodeMirror view of the open New Page dialog.
const VIEW = "document.querySelector('#note-create-dialog #content-editor').shadowRoot.querySelector('.cm-content').cmTile.root.view";

async function withHosts(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp04a2-'));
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
    db.prepare("INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at) VALUES (?, 'alpha-1.png', 'alpha-1.png', 'png', 'image/png', 1, 1, datetime('now'))").run(project.id);
    const assetId = db.prepare('SELECT id FROM assets ORDER BY id DESC LIMIT 1').get().id;
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    noteService.createNote({ chapterId: chapter.id, title: 'Existing Chapter Page' });
    noteService.createNote({ bookId: book.id, title: 'Existing Direct Page' });
    const origin = `http://127.0.0.1:${server.address().port}`;

    const errors = [];
    const consoleErrors = [];
    const posts = [];
    const navigations = [];
    const editorChunks = [];
    let watching = false;
    let hostPath = null;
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

    const dialog = page.locator('#note-create-dialog');
    const toolbar = dialog.getByRole('toolbar', { name: 'Markdown formatting' });
    const form = dialog.locator('#note-form');
    const projects = dialog.locator('#note-projects-form');
    const assets = dialog.locator('#note-assets-form');
    const openDropdown = async (dropdown) => {
      if (!await dropdown.evaluate((node) => node.open)) await dropdown.locator('summary').click();
      await expect(dropdown).toHaveAttribute('open', '');
    };
    const pathOf = (host) => (host === 'Chapter' ? `/notes/chapters/${chapter.id}` : `/notes/books/${book.id}`);
    const t = {
      app, db, origin, project, other, assetId, book, chapter, noteService, posts, navigations, editorChunks, dialog, toolbar, form, consoleErrors,
      editor: dialog.locator('#content-editor .cm-content'),
      tool: (name) => toolbar.getByRole('button', { name, exact: true }),
      title: dialog.locator('[name="title"]'),
      create: dialog.getByRole('button', { name: 'Create', exact: true }),
      close: dialog.getByRole('button', { name: 'Close New Page' }),
      summary: dialog.locator('[data-dialog-error]'),
      errorText: dialog.locator('[data-dialog-error-text]'),
      feedback: page.locator('[data-dialog-feedback]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      trigger: page.locator('.page-heading [data-dialog-open="note-create-dialog"]'),
      projectInput: (id) => projects.locator(`input[value="${id}"]`),
      assetInput: (id) => assets.locator(`input[value="${id}"]`),
      chooseProject: async (id) => {
        await openDropdown(projects);
        await t.projectInput(id).check();
        await projects.locator('summary').click();
      },
      chooseAsset: async (id) => {
        await expect(dialog.locator('[data-note-assets]')).toBeVisible();
        await openDropdown(assets);
        await t.assetInput(id).check();
        await assets.locator('summary').click();
      },
      markdown: () => form.evaluate((node) => node.__creatorCrateNotesEditor.getMarkdown()),
      // The dialog guard's own question: does closing now ask first?
      guarded: async () => {
        await t.close.click();
        const asked = await t.confirmation.isVisible();
        if (asked) await t.confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
        return asked;
      },
      createPosts: () => posts.filter((request) => new URL(request.url()).pathname === '/notes'),
      lastBody: () => {
        const request = t.createPosts().at(-1);
        const body = new URLSearchParams(request.postData() || '');
        return {
          has: body.has('content'), content: body.get('content'), title: body.get('title'),
          bookId: body.get('bookId'), chapterId: body.get('chapterId'),
          projectIds: body.getAll('projectIds[]').concat(body.getAll('projectIds')),
          assetIds: body.getAll('assetIds[]').concat(body.getAll('assetIds')),
        };
      },
      pages: () => noteService.listNotes(),
      latest: () => noteService.getNote(noteService.listNotes().map((note) => note.id).sort((a, b) => a - b).at(-1)),
      noteAssets: (id) => db.prepare('SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id').all(id).map((row) => row.asset_id),
      parentTitles: (host) => (host === 'Chapter'
        ? noteService.listNotesForChapter(chapter.id).map((note) => note.title)
        : bookService.listBookContents(book.id).filter(({ type }) => type === 'page').map(({ page: p }) => p.title)),
      pathOf,
      visit: async (host) => {
        watching = false;
        hostPath = pathOf(host);
        await page.goto(origin + hostPath);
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
        await t.trigger.first().click();
        await expect(dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
      },
      // Puts the whole fixture into the editor as one input (a paste would).
      paste: (text) => page.evaluate(({ view, value }) => {
        // eslint-disable-next-line no-new-func
        const cm = new Function(`return ${view}`)();
        cm.focus();
        cm.dispatch({ changes: { from: 0, to: cm.state.doc.length, insert: value }, selection: { anchor: value.length }, userEvent: 'input.paste' });
      }, { view: VIEW, value: text }),
      setCaret: (pos) => page.evaluate(({ view, at }) => {
        // eslint-disable-next-line no-new-func
        const cm = new Function(`return ${view}`)();
        cm.focus();
        cm.dispatch({ selection: { anchor: at }, scrollIntoView: true });
      }, { view: VIEW, at: pos }),
      line: () => page.evaluate((view) => {
        // eslint-disable-next-line no-new-func
        const cm = new Function(`return ${view}`)();
        return cm.state.doc.lineAt(cm.state.selection.main.head).number;
      }, VIEW),
      atEnd: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+End');
        await page.keyboard.insertText(text);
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
      clean: async (label) => {
        await expect(t.title, label).toHaveValue('');
        expect(await t.markdown(), label).toBe('');
        await expect(t.tool('Undo'), label).toBeDisabled();
        await expect(t.tool('Redo'), label).toBeDisabled();
        await expect(t.projectInput(project.id), label).not.toBeChecked();
        await expect(dialog.locator('[data-dialog-error]'), label).toBeHidden();
      },
      dropFetch: () => page.evaluate(() => { window.__fetch = window.fetch; window.fetch = undefined; }),
      restoreFetch: () => page.evaluate(() => { window.fetch = window.__fetch; }),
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

for (const host of HOSTS) {
  test(`A/B: ${host} New Page mounts CodeMirror and creates exact source, placement and connections in place`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await withHosts(page, async (t) => {
      const response = await page.request.get(t.origin + t.pathOf(host));
      expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
      await t.visit(host);
      await t.open();
      await t.single();
      expect(await t.form.getAttribute('data-notes-editor-engine')).toBe('codemirror');
      expect(await t.form.getAttribute('data-notes-editor-new-content')).toBe('');
      expect(await t.form.evaluate((node) => ({
        preservesSource: node.__creatorCrateNotesEditor.preservesSource,
        createsContent: node.__creatorCrateNotesEditor.createsContent,
        refuses: node.__creatorCrateNotesEditor.refusesNativeSubmission,
      }))).toEqual({ preservesSource: true, createsContent: true, refuses: true });
      expect(t.editorChunks).toEqual([200]);
      await t.clean('first open');
      // A clean creation dialog closes without asking.
      expect(await t.guarded()).toBe(false);
      await expect(t.dialog).toBeHidden();
      await t.open();

      const source = `\n\t${host} first line  \n\n\`\`\`sh\n    echo "ok"\n\`\`\`\n<b>kept</b> — ✓\n\n`;
      await t.title.fill(`${host} Created`);
      await t.paste(source);
      await t.atEnd('typed');
      const expected = `${source}typed`;
      expect(esc(await t.markdown())).toBe(esc(expected));
      await t.chooseProject(t.project.id);
      await t.chooseAsset(t.assetId);
      await t.shot(`ab-${host.toLowerCase()}-draft.png`, t.dialog);
      await t.create.click();

      await expect(t.dialog).toBeHidden();
      await expect(t.feedback).toContainText(`Page “${host} Created” created.`);
      await t.kept();
      expect(t.createPosts()).toHaveLength(1);
      const body = t.lastBody();
      expect(body.has).toBe(true);
      expect(esc(body.content)).toBe(esc(expected));
      expect(body.title).toBe(`${host} Created`);
      if (host === 'Chapter') {
        expect(body).toMatchObject({ chapterId: String(t.chapter.id), bookId: null });
      } else {
        expect(body).toMatchObject({ bookId: String(t.book.id), chapterId: null });
      }
      const created = t.latest();
      expect(t.pages()).toHaveLength(3);
      expect(esc(created.content)).toBe(esc(expected));
      expect(created).toMatchObject({
        title: `${host} Created`,
        book_id: t.book.id,
        chapter_id: host === 'Chapter' ? t.chapter.id : null,
      });
      expect(created.projectIds).toEqual([t.project.id]);
      expect(t.noteAssets(created.id)).toEqual([t.assetId]);
      // Ordering: appended after the parent's existing Page.
      expect(t.parentTitles(host)).toEqual([host === 'Chapter' ? 'Existing Chapter Page' : 'Existing Direct Page', `${host} Created`]);
      await expect(page.locator('[data-page-view]')).toHaveAttribute('href', `/notes/${created.id}`);
      const listed = host === 'Chapter'
        ? page.locator('.notes-chapter-pages .notes-page-nav-link')
        : page.locator('.notes-book-detail-sidebar:not(.notes-book-detail-sidebar--embedded) .notes-book-nav-list > .notes-book-nav-page > a.notes-book-nav-page-link');
      await expect(listed).toHaveText([host === 'Chapter' ? 'Existing Chapter Page' : 'Existing Direct Page', `${host} Created`]);

      // A new session: nothing from the created one.
      await t.open();
      await t.single();
      await t.clean('after create');
      await expect(t.assetInput(t.assetId)).toHaveCount(0);
      expect(await t.guarded()).toBe(false);
      await expect(t.dialog).toBeHidden();
      expect(t.createPosts()).toHaveLength(1);
      expect(t.consoleErrors).toEqual([]);
    });
  });
}

test('C: exact fixtures and an explicitly empty body are stored as sent', async ({ page }) => {
  await withHosts(page, async (t) => {
    const hosts = ['Chapter', 'Book'];
    let index = 0;
    for (const [name, source] of Object.entries(FIXTURES)) {
      const host = hosts[index % 2];
      index += 1;
      await test.step(`${name} (${host})`, async () => {
        await t.visit(host);
        await t.open();
        await t.title.fill(name);
        await t.paste(source);
        expect(esc(await t.markdown())).toBe(esc(source));
        await t.create.click();
        await expect(t.dialog).toBeHidden();
        expect(esc(t.lastBody().content)).toBe(esc(source));
        expect(esc(t.latest().content)).toBe(esc(source));
        expect(t.latest().title).toBe(name);
      });
    }

    // An intentional empty body is sent as '' — never left out, never a stale draft.
    for (const host of hosts) {
      await test.step(`empty (${host})`, async () => {
        await t.visit(host);
        await t.open();
        await t.title.fill('Stale');
        await t.atEnd('stale draft words');
        await t.close.click();
        await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
        await expect(t.dialog).toBeHidden();
        await t.open();
        await t.clean('after discard');
        await t.title.fill(`Empty ${host}`);
        await t.create.click();
        await expect(t.dialog).toBeHidden();
        expect(t.lastBody()).toMatchObject({ has: true, content: '', title: `Empty ${host}` });
        expect(esc(t.latest().content)).toBe(esc(''));
        // Emptied after typing: still ''.
        await t.open();
        await t.title.fill(`Emptied ${host}`);
        await t.atEnd('to be removed');
        await page.keyboard.press('Control+A');
        await page.keyboard.press('Delete');
        await t.create.click();
        await expect(t.dialog).toBeHidden();
        expect(t.lastBody()).toMatchObject({ has: true, content: '' });
        expect(esc(t.latest().content)).toBe(esc(''));
      });
    }
    expect(t.pages().map((note) => note.title)).not.toContain('Stale');
    expect(t.createPosts()).toHaveLength(Object.keys(FIXTURES).length + 4);
  });
});

test('D1: a validation refusal keeps the draft, placement, connections and history; the corrected retry creates once', async ({ page }) => {
  await withHosts(page, async (t) => {
    for (const host of HOSTS) {
      await test.step(host, async () => {
        const before = t.pages().length;
        await t.visit(host);
        await t.open();
        await t.paste('Kept\tbody  \n');
        await t.chooseProject(t.project.id);
        await t.create.click();
        await expect(t.dialog.locator('#note-create-title-error')).toHaveText('Title is required.');
        await expect(t.title).toBeFocused();
        await expect(t.dialog).toBeVisible();
        expect(t.pages()).toHaveLength(before);
        expect(esc(await t.markdown())).toBe(esc('Kept\tbody  \n'));
        await expect(t.projectInput(t.project.id)).toBeChecked();
        await expect(t.tool('Undo')).toBeEnabled();
        await t.single();
        await t.title.fill(`Corrected ${host}`);
        await t.create.click();
        await expect(t.dialog).toBeHidden();
        expect(t.pages()).toHaveLength(before + 1);
        expect(t.latest()).toMatchObject({ title: `Corrected ${host}`, content: 'Kept\tbody  \n', chapter_id: host === 'Chapter' ? t.chapter.id : null });
        expect(t.latest().projectIds).toEqual([t.project.id]);
        await t.kept();
      });
    }
    expect(t.createPosts()).toHaveLength(4);
  });
});

test('D2: a definite failure keeps the exact draft; a delayed success is sent once and cannot be dismissed', async ({ page }) => {
  await withHosts(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    const source = '\n  failure draft\t\n';
    await t.title.fill('Failed then created');
    await t.paste(source);
    // ID-05 supersession: a keyed New Page's definite non-commit is the typed
    // `execution-failed` answer, held by the recovery panel as safe to retry
    // (the original operation, never a new one).
    await page.route('**/notes', (route) => (route.request().method() === 'POST'
      ? route.fulfill({
        status: 500,
        contentType: 'application/json',
        body: JSON.stringify({ status: 'error', code: 'CREATION_NOT_COMMITTED', message: 'The creation did not complete. Retry the same submission.', creation: { disposition: 'execution-failed' } }),
      })
      : route.continue()), { times: 1 });
    await t.create.click();
    await expect(t.dialog.locator('[data-creation-recovery]')).toContainText('The original submission did not complete. Retrying it is safe.');
    await expect(t.dialog).toBeVisible();
    expect(t.pages()).toHaveLength(2);
    expect(esc(await t.markdown())).toBe(esc(source));
    await expect(t.tool('Undo')).toBeEnabled();

    // The retry, held in flight: duplicate activation sends nothing more.
    let release;
    const held = new Promise((resolve) => { release = resolve; });
    await page.route('**/notes', async (route) => {
      if (route.request().method() === 'POST') await held;
      return route.continue();
    }, { times: 1 });
    await t.create.click();
    await expect(t.dialog).toHaveAttribute('data-dialog-state', 'pending');
    await expect(t.create).toBeDisabled();
    await t.title.press('Enter').catch(() => {});
    await page.keyboard.press('Control+Enter');
    await page.keyboard.press('Escape');
    await t.close.click({ force: true }).catch(() => {});
    await expect(t.dialog).toBeVisible();
    await expect(t.confirmation).toBeHidden();
    expect(t.createPosts()).toHaveLength(2);
    release();
    await expect(t.dialog).toBeHidden();
    expect(t.createPosts()).toHaveLength(2);
    expect(t.pages()).toHaveLength(3);
    expect(esc(t.latest().content)).toBe(esc(source));
    await t.kept();
    await t.open();
    await t.clean('after delayed success');
    await t.close.click();
  });
});

// ID-05 supersession (ARCHITECTURE.md "Notes creation dialogs (ID-05)"):
// New Page is keyed, so the uncertain outcome is held by the shared recovery
// panel under the original operation (not the dialog's error summary, the
// update path's outstanding exact write or a speculative host read), a native
// refusal while uncertain keeps the earlier submission's uncertainty apart from
// "nothing was sent this time", and Check result settles it without a POST.
const PANEL_UNCONFIRMED = "We couldn't confirm whether your submission was completed. Your draft is still here.";
const NATIVE_REFUSED_UNRESOLVED = 'This browser cannot send the submission from here, so nothing was sent this time. The earlier submission may still have completed: check its result before submitting again. Your draft is kept here.';

test('D3: a committed create whose answer is lost is held as uncertain, sends nothing natively, and is settled by Check result', async ({ page }) => {
  await withHosts(page, async (t) => {
    const panel = t.dialog.locator('[data-creation-recovery]');
    for (const host of HOSTS) {
      await test.step(host, async () => {
        const before = t.pages().length;
        await t.visit(host);
        await t.open();
        const source = `${host} lost answer\n\tkept  \n`;
        await t.title.fill(`${host} Uncertain`);
        await t.paste(source);
        await t.chooseProject(t.project.id);
        await page.route('**/notes', async (route) => {
          if (route.request().method() !== 'POST') return route.continue();
          await route.fetch();
          return route.abort('connectionreset');
        }, { times: 1 });
        await t.create.click();
        await expect(panel).toContainText(PANEL_UNCONFIRMED);
        await expect(t.summary).toBeHidden();
        await expect(t.dialog).toBeVisible();
        // Committed: exactly one record, with the submitted source and associations.
        expect(t.pages()).toHaveLength(before + 1);
        const committed = t.latest();
        expect(committed).toMatchObject({ title: `${host} Uncertain`, content: source, chapter_id: host === 'Chapter' ? t.chapter.id : null });
        expect(committed.projectIds).toEqual([t.project.id]);
        // The draft is kept; creation never uses the update path's exact-write hold.
        await expect(t.title).toHaveValue(`${host} Uncertain`);
        expect(esc(await t.markdown())).toBe(esc(source));
        expect(await t.form.evaluate((node) => node.__creatorCrateNotesEditor.outstandingExactWrite())).toBeNull();
        const postsAfterLoss = t.createPosts().length;
        await t.shot(`d3-${host.toLowerCase()}-uncertain.png`, t.dialog);

        // Missing transport while unresolved: refused, nothing native, the
        // uncertainty stays.
        await t.dropFetch();
        await t.create.click();
        await expect(t.errorText).toHaveText(NATIVE_REFUSED_UNRESOLVED);
        await expect(panel).toContainText(PANEL_UNCONFIRMED);
        await page.waitForTimeout(300);
        expect(t.createPosts()).toHaveLength(postsAfterLoss);
        await t.kept();
        expect(t.pages()).toHaveLength(before + 1);
        await expect(t.title).toHaveValue(`${host} Uncertain`);
        await expect(t.projectInput(t.project.id)).toBeChecked();
        await t.restoreFetch();
        await t.shot(`d3-${host.toLowerCase()}-refused-while-uncertain.png`, t.dialog);

        // The authoritative read settles it; the host shows the Page.
        await panel.getByRole('button', { name: 'Check result', exact: true }).click();
        await expect(t.dialog).toBeHidden();
        const listed = host === 'Chapter'
          ? page.locator('.notes-chapter-pages .notes-page-nav-link')
          : page.locator('.notes-book-detail-sidebar:not(.notes-book-detail-sidebar--embedded) .notes-book-nav-list > .notes-book-nav-page > a.notes-book-nav-page-link');
        await expect(listed.filter({ hasText: `${host} Uncertain` })).toHaveCount(1);
        await t.open();
        await t.clean('after recovery');
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        expect(t.createPosts()).toHaveLength(postsAfterLoss);
        expect(t.pages()).toHaveLength(before + 1);
        await t.kept();
      });
    }
  });
});

// The WP04A-2 characterization (a second Create after a lost answer made a
// second Page: { afterLoss: 1, afterRetry: 2, posts: 2 }) is now a regression:
// the second Create resends the original under its key and returns it.
test('D4 (regression): after a lost answer, a second Create returns the original Page; no duplicate', async ({ page }) => {
  await withHosts(page, async (t) => {
    await t.visit('Chapter');
    await t.open();
    await t.title.fill('Retried');
    await t.paste('retried body\n');
    await page.route('**/notes', async (route) => {
      if (route.request().method() !== 'POST') return route.continue();
      await route.fetch();
      return route.abort('connectionreset');
    }, { times: 1 });
    await t.create.click();
    await expect(t.dialog.locator('[data-creation-recovery]')).toContainText(PANEL_UNCONFIRMED);
    await expect(t.create).toBeEnabled();
    const counts = { afterLoss: t.pages().filter((note) => note.title === 'Retried').length };
    await t.create.click();
    await expect(t.dialog).toBeHidden();
    counts.afterRetry = t.pages().filter((note) => note.title === 'Retried').length;
    counts.posts = t.createPosts().length;
    counts.keys = new Set(t.createPosts().map((request) => request.headers()['idempotency-key'])).size;
    expect(counts).toEqual({ afterLoss: 1, afterRetry: 1, posts: 2, keys: 1 });
  });
});

for (const host of HOSTS) {
  test(`E: ${host} New Page refuses native submission after, before and without its editor; a retry creates exactly`, async ({ page }) => {
    await withHosts(page, async (t) => {
      // After initialization.
      await t.visit(host);
      await t.open();
      await t.title.fill(`${host} Native`);
      await t.paste('native\tdraft  \n\nline');
      await t.chooseProject(t.other.id);
      await t.dropFetch();
      await t.create.click();
      await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
      await page.waitForTimeout(300);
      expect(t.createPosts()).toHaveLength(0);
      await t.kept();
      await expect(t.dialog).toBeVisible();
      await expect(t.create).toBeEnabled();
      await t.single();
      await expect(t.title).toHaveValue(`${host} Native`);
      expect(esc(await t.markdown())).toBe(esc('native\tdraft  \n\nline'));
      await expect(t.projectInput(t.other.id)).toBeChecked();
      await expect(t.tool('Undo')).toBeEnabled();
      await t.tool('Undo').click();
      await expect.poll(t.markdown).toBe('');
      await t.tool('Redo').click();
      await expect.poll(t.markdown).toBe('native\tdraft  \n\nline');
      expect(await t.guarded()).toBe(true);
      await expect(t.dialog).toBeVisible();
      await t.shot(`e-${host.toLowerCase()}-refused.png`, t.dialog);
      await t.restoreFetch();
      await t.create.click();
      await expect(t.dialog).toBeHidden();
      expect(t.createPosts()).toHaveLength(1);
      expect(t.lastBody()).toMatchObject({ has: true, content: 'native\tdraft  \n\nline' });
      expect(esc(t.latest().content)).toBe(esc('native\tdraft  \n\nline'));
      expect(t.latest().projectIds).toEqual([t.other.id]);

      // While the engine is still loading: the visible source is refused too,
      // and what was typed meanwhile becomes the editor's draft.
      let release;
      let startedResolve;
      const started = new Promise((resolve) => { startedResolve = resolve; });
      const hold = new Promise((resolve) => { release = resolve; });
      await page.route('**/assets/notes-editor-codemirror-*.js', async (route) => {
        startedResolve();
        await hold;
        return route.continue();
      });
      await t.visit(host);
      await started;
      await t.trigger.first().click();
      await expect(t.dialog).toBeVisible();
      const textarea = t.dialog.locator('[data-notes-editor-source]');
      await expect(textarea).toBeVisible();
      await expect(t.dialog.locator('.cm-editor')).toHaveCount(0);
      await t.title.fill(`${host} Loading`);
      await textarea.fill('typed while\nloading\t');
      await t.dropFetch();
      await t.create.click();
      await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
      await page.waitForTimeout(300);
      expect(t.createPosts()).toHaveLength(1);
      await t.kept();
      release();
      await expect(t.editor).toBeVisible();
      await t.single();
      expect(esc(await t.markdown())).toBe(esc('typed while\nloading\t'));
      await t.restoreFetch();
      await t.create.click();
      await expect(t.dialog).toBeHidden();
      expect(t.lastBody()).toMatchObject({ has: true, content: 'typed while\nloading\t' });
      expect(esc(t.latest().content)).toBe(esc('typed while\nloading\t'));
      await page.unroute('**/assets/notes-editor-codemirror-*.js');

      // A failed engine load: the textarea stays, still refused without fetch,
      // and sends its own LF source once fetch is back.
      await page.route('**/assets/notes-editor-codemirror-*.js', (route) => route.abort());
      await t.visit(host);
      await t.trigger.first().click();
      await expect(t.dialog).toBeVisible();
      await expect(textarea).toBeVisible();
      await t.title.fill(`${host} Fallback`);
      await textarea.fill('fallback\tsource  \n');
      await t.dropFetch();
      await t.create.click();
      await expect(t.errorText).toHaveText(NATIVE_REFUSAL);
      await page.waitForTimeout(300);
      expect(t.createPosts()).toHaveLength(2);
      await t.kept();
      await t.restoreFetch();
      await t.create.click();
      await expect(t.dialog).toBeHidden();
      expect(t.lastBody()).toMatchObject({ has: true, content: 'fallback\tsource  \n' });
      expect(esc(t.latest().content)).toBe(esc('fallback\tsource  \n'));
      await page.unroute('**/assets/notes-editor-codemirror-*.js');
      expect(t.pages().filter((note) => note.title.startsWith(host))).toHaveLength(3);
      // The failed chunk is the only console error (the loader's own warning is a warning).
      expect(t.consoleErrors.filter((text) => !/notes-editor-codemirror|ERR_FAILED|Failed to fetch dynamically imported module/.test(text))).toEqual([]);
    });
  });
}

for (const host of HOSTS) {
  test(`F: ${host} New Page dismissal, Keep Editing, Discard, repeated reopen and host refresh keep one current editor`, async ({ page }) => {
    await withHosts(page, async (t) => {
      await t.visit(host);
      await t.open();
      const controller = await t.form.evaluateHandle((node) => node.__creatorCrateNotesEditor);
      await t.title.fill('Dirty');
      await t.atEnd('dirty words');
      await t.chooseProject(t.project.id);
      await expect(t.tool('Undo')).toBeEnabled();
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
        await expect(t.projectInput(t.project.id)).toBeChecked();
        await expect(t.tool('Undo')).toBeEnabled();
      }
      await t.close.click();
      await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
      await expect(t.dialog).toBeHidden();
      await expect(t.trigger.first()).toBeFocused();
      for (let round = 1; round <= 3; round += 1) {
        await t.open();
        await t.single();
        await t.clean(`reopen ${round}`);
        expect(await t.form.evaluate((node, prior) => node.__creatorCrateNotesEditor === prior, controller)).toBe(true);
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
      }

      // A successful create refreshes the host; the dialog's editor stays the one.
      await t.open();
      await t.title.fill(`${host} Lifecycle`);
      await t.atEnd('lifecycle body');
      await t.create.click();
      await expect(t.dialog).toBeHidden();
      await expect(t.feedback).toContainText(`Page “${host} Lifecycle” created.`);
      await expect.poll(() => t.parentTitles(host).includes(`${host} Lifecycle`)).toBe(true);
      const listed = host === 'Chapter'
        ? page.locator('.notes-chapter-pages .notes-page-nav-link')
        : page.locator('.notes-book-detail-sidebar:not(.notes-book-detail-sidebar--embedded) .notes-book-nav-list > .notes-book-nav-page > a.notes-book-nav-page-link');
      await expect(listed.filter({ hasText: `${host} Lifecycle` })).toHaveCount(1);
      await t.open();
      await t.single();
      await t.clean('after create and refresh');
      expect(await t.form.evaluate((node, prior) => node.__creatorCrateNotesEditor === prior, controller)).toBe(true);
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      expect(t.createPosts()).toHaveLength(1);
      await t.kept();
    });
  });
}

for (const host of HOSTS) {
  test(`G1: ${host} New Page offers the accepted editor capabilities`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await withHosts(page, async (t) => {
      await t.visit(host);
      await t.open();
      const source = '# First\n\nAlpha words here.\n\n## Second\n\n```js\nreturn 1;\n```\n\nEnd line\n';
      await t.paste(source);
      for (const name of ['Bold', 'Italic', 'Strikethrough', 'Quote', 'Bullet list', 'Numbered list', 'Task list', 'Link',
        'Inline code', 'Code block', 'Horizontal rule', 'Insert table', 'Edit table', 'Go to heading', 'Go to line', 'Find and replace']) {
        await expect(t.tool(name), name).toHaveCount(1);
      }

      // Bold, Undo and Redo.
      await t.setCaret(source.indexOf('Alpha'));
      await page.keyboard.press('Shift+Control+ArrowRight');
      await t.tool('Bold').click();
      await expect.poll(t.markdown).toContain('**Alpha** words');
      await t.tool('Undo').click();
      await expect.poll(t.markdown).toBe(source);
      await page.keyboard.press('Control+y');
      await expect.poll(t.markdown).toContain('**Alpha** words');
      await t.tool('Undo').click();
      await expect.poll(t.markdown).toBe(source);

      // Heading 5 and 6.
      await t.setCaret(source.indexOf('End line'));
      await t.tool('Heading').click();
      await t.dialog.getByRole('menu', { name: 'Heading' }).getByRole('menuitem', { name: 'Heading 5' }).click();
      await expect.poll(t.markdown).toContain('\n##### End line\n');
      await t.tool('Heading').click();
      await t.dialog.getByRole('menu', { name: 'Heading' }).getByRole('menuitem', { name: 'Heading 6' }).click();
      await expect.poll(t.markdown).toContain('\n###### End line\n');

      // Go to heading.
      await t.tool('Go to heading').click();
      const outline = t.dialog.getByRole('menu', { name: 'Go to heading' });
      await expect(outline).toBeVisible();
      await expect(outline.getByRole('menuitem')).toHaveCount(3);
      await outline.getByRole('menuitem').nth(1).click();
      await expect.poll(t.line).toBe(5);

      // Go to Line.
      await t.tool('Go to line').click();
      const lineField = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
      await expect(lineField).toBeVisible();
      await lineField.fill('3');
      await page.keyboard.press('Enter');
      await expect(lineField).toHaveCount(0);
      await expect.poll(t.line).toBe(3);

      // Find and Replace; Escape closes only the panel.
      await page.keyboard.press('Control+f');
      const search = t.dialog.locator('#content-editor .cm-search');
      await expect(search).toBeVisible();
      await search.locator('input[name="search"]').fill('words');
      await search.locator('input[name="replace"]').fill('terms');
      await search.getByRole('button', { name: 'replace all' }).click();
      await expect.poll(t.markdown).toContain('Alpha terms here.');
      await page.keyboard.press('Escape');
      await expect(search).toHaveCount(0);
      await expect(t.dialog).toBeVisible();

      // Table insertion, structural editing and cell navigation.
      await t.setCaret((await t.markdown()).length);
      await t.tool('Insert table').click();
      const tablePopup = t.dialog.getByRole('dialog', { name: 'Insert table' });
      await tablePopup.getByLabel('Columns').fill('2');
      await tablePopup.getByLabel('Rows').fill('1');
      await tablePopup.getByLabel('Rows').press('Enter');
      await expect.poll(t.markdown).toContain('| Column 1 | Column 2 |\n| -------- | -------- |\n|          |          |');
      await page.keyboard.type('Name');
      await page.keyboard.press('Tab');
      await page.keyboard.type('Role');
      await expect.poll(t.markdown).toContain('| Name | RoleColumn 2 |');
      await page.keyboard.press('Shift+Tab');
      await page.keyboard.type('X');
      await expect.poll(t.markdown).toMatch(/\| X?Name ?X?/);
      await expect(t.tool('Edit table')).toBeEnabled();
      await t.tool('Edit table').click();
      await t.dialog.getByRole('menu', { name: 'Edit table' }).getByRole('menuitem', { name: 'Insert row below' }).focus();
      await page.keyboard.press('Enter');
      await expect.poll(async () => (await t.markdown()).split('\n').filter((row) => row.startsWith('|')).length).toBe(4);

      // Fenced-code indentation.
      await t.setCaret((await t.markdown()).indexOf('return 1;'));
      await page.keyboard.press('Tab');
      await expect.poll(t.markdown).toMatch(/\n(\t| {2,4})return 1;\n/);
      await page.keyboard.press('Shift+Tab');
      await expect.poll(t.markdown).toMatch(/\nreturn 1;\n/);

      // Ctrl+M focus escape.
      await t.setCaret(0);
      await page.keyboard.press('Control+m');
      await page.keyboard.press('Tab');
      expect(await page.evaluate(() => Boolean(document.querySelector('#note-create-dialog #content-editor')
        .shadowRoot.activeElement?.classList.contains('cm-content')))).toBe(false);
      await expect(t.dialog).toBeVisible();

      // Contextual help and Keep open, which the next open honors.
      const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
      await toggle.click();
      await expect(toggle).toHaveAttribute('aria-expanded', 'true');
      const keep = t.dialog.locator('.notes-cm-help').getByRole('checkbox', { name: 'Keep open' });
      await keep.check();
      await t.shot(`g1-${host.toLowerCase()}-capabilities.png`, t.dialog);
      await t.close.click();
      await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
      await expect(t.dialog).toBeHidden();
      await t.open();
      await t.clean('after capabilities');
      await expect(t.dialog.getByRole('button', { name: 'Markdown help' })).toHaveAttribute('aria-expanded', 'true');
      await expect(t.dialog.locator('.notes-cm-help').getByRole('checkbox', { name: 'Keep open' })).toBeChecked();
      await t.dialog.locator('.notes-cm-help').getByRole('checkbox', { name: 'Keep open' }).uncheck();
      await t.close.click();
      await expect(t.dialog).toBeHidden();
      expect(t.createPosts()).toHaveLength(0);
    });
  });
}

// The drawn caret and every clipping box between the source and the window
// (WP04A-1-F2 B: measured from the drawn cursor and the selection's own side).
const caretFacts = (page) => page.evaluate(() => {
  const host = document.querySelector('#note-create-dialog #content-editor');
  const view = host.shadowRoot.querySelector('.cm-content').cmTile.root.view;
  const box = (b) => ({ top: b.top, bottom: b.bottom, left: b.left, right: b.right });
  const { head, assoc } = view.state.selection.main;
  const drawn = [...host.shadowRoot.querySelectorAll('.cm-cursorLayer .cm-cursor')]
    .map((cursor) => box(cursor.getBoundingClientRect()))
    .filter((rect) => rect.bottom > rect.top);
  const atAssoc = view.coordsAtPos(head, assoc || 1);
  let clip = { top: 0, left: 0, bottom: innerHeight, right: innerWidth };
  for (let node = view.scrollDOM; node;) {
    if (node.nodeType === 1 && (node === view.scrollDOM || getComputedStyle(node).overflowY !== 'visible')) {
      const rect = node.getBoundingClientRect();
      clip = { top: Math.max(clip.top, rect.top), bottom: Math.min(clip.bottom, rect.bottom), left: Math.max(clip.left, rect.left), right: Math.min(clip.right, rect.right) };
    }
    node = node.parentNode instanceof ShadowRoot ? node.parentNode.host : node.parentElement;
  }
  const caret = drawn[0] || null;
  const inside = (rect) => Boolean(rect) && rect.top >= clip.top - 0.5 && rect.bottom <= clip.bottom + 0.5
    && rect.left >= clip.left - 0.5 && rect.right <= clip.right + 0.5;
  const dialog = host.closest('dialog');
  const body = host.closest('.app-dialog-body');
  const area = { top: Math.max(clip.top, 0), bottom: Math.min(clip.bottom, innerHeight) };
  return {
    line: view.state.doc.lineAt(head).number,
    focused: view.hasFocus,
    drawnCount: drawn.length,
    caret,
    atAssoc: atAssoc && box(atAssoc),
    visible: inside(caret),
    visibleHeight: Math.round(Math.max(0, area.bottom - area.top)),
    sideways: [dialog, body, dialog.querySelector('#note-form')].some((node) => node.scrollWidth > node.clientWidth + 1),
    documentSideways: document.documentElement.scrollWidth > innerWidth + 1,
    dialogLeft: dialog.getBoundingClientRect().left,
    dialogRight: dialog.getBoundingClientRect().right,
  };
});
const frames = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const WRAPPED_SOURCE = Array.from({ length: 50 }, (_, i) => `Editing line ${i + 1}: ${'a short phrase with wrapped words '.repeat(4)}`).join('\n');
const VIEWPORTS = [
  { name: 'desktop', width: 1280, height: 900 },
  { name: '390', width: 390, height: 800 },
  { name: '320x640', width: 320, height: 640 },
  { name: '1024x420', width: 1024, height: 420 },
];

test('G2: both New Page dialogs keep a usable source, menus, Find with help, Go to Line and their actions at desktop and compact sizes', async ({ page }) => {
  await withHosts(page, async (t) => {
    for (const host of HOSTS) {
      for (const viewport of VIEWPORTS) {
        await test.step(`${host} ${viewport.name}`, async () => {
          const label = `${host} ${viewport.name}`;
          await page.setViewportSize({ width: viewport.width, height: viewport.height });
          await t.visit(host);
          await t.open();
          await t.single();
          await t.paste(WRAPPED_SOURCE);
          // Toolbar wraps naturally, never sideways.
          const toolbarFacts = await t.toolbar.evaluate((node) => ({
            sideways: node.scrollWidth > node.clientWidth + 1,
            right: node.getBoundingClientRect().right,
          }));
          expect(toolbarFacts.sideways, label).toBe(false);
          expect(toolbarFacts.right, label).toBeLessThanOrEqual(viewport.width + 0.5);
          // A toolbar menu opens and is reachable.
          await t.tool('Heading').click();
          const headingMenu = t.dialog.getByRole('menu', { name: 'Heading' });
          await expect(headingMenu, label).toBeVisible();
          await expect(headingMenu.getByRole('menuitem', { name: 'Heading 6' }), label).toBeInViewport();
          await page.keyboard.press('Escape');
          await expect(headingMenu, label).toBeHidden();
          await expect(t.dialog, label).toBeVisible();

          // Find and expanded help together, with real typing and a visible caret.
          const toggle = t.dialog.getByRole('button', { name: 'Markdown help' });
          if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
          await t.setCaret(WRAPPED_SOURCE.indexOf('Editing line 30'));
          await page.keyboard.press('Control+f');
          await expect(t.dialog.locator('#content-editor .cm-search input[name="search"]'), label).toBeVisible();
          await t.editor.click();
          await t.setCaret(WRAPPED_SOURCE.indexOf('Editing line 30'));
          await page.keyboard.type('Z');
          await frames(page);
          await expect.poll(async () => (await caretFacts(page)).visible, label).toBe(true);
          expect(await t.markdown(), label).toContain('ZEditing line 30');
          // A soft-wrapped End: measured from the drawn caret.
          await page.keyboard.press('End');
          await frames(page);
          const facts = await caretFacts(page);
          expect(facts.focused, label).toBe(true);
          expect(facts.drawnCount, label).toBe(1);
          expect(facts.visible, `${label}: ${JSON.stringify(facts)}`).toBe(true);
          expect(Math.abs(facts.caret.top - facts.atAssoc.top), label).toBeLessThanOrEqual(1);
          expect(facts.visibleHeight, label).toBeGreaterThanOrEqual(60);
          expect(facts.sideways, label).toBe(false);
          expect(facts.documentSideways, label).toBe(false);
          expect(facts.dialogLeft, label).toBeGreaterThanOrEqual(-0.5);
          expect(facts.dialogRight, label).toBeLessThanOrEqual(viewport.width + 0.5);
          await t.shot(`g2-${host.toLowerCase()}-${viewport.name}-find-help.png`);
          await page.keyboard.press('Control+z');
          await expect.poll(t.markdown, label).toBe(WRAPPED_SOURCE);

          // Go to Line stays visible and usable.
          await page.keyboard.press('Escape');
          await t.tool('Go to line').click();
          const lineField = t.dialog.locator('#content-editor .cm-panel.cm-goto-line input[name="line"]');
          await expect(lineField, label).toBeVisible();
          await expect(lineField, label).toBeInViewport();
          await lineField.fill('45');
          await page.keyboard.press('Enter');
          await expect.poll(t.line, label).toBe(45);
          await frames(page);
          await expect.poll(async () => (await caretFacts(page)).visible, label).toBe(true);
          // Create and Close remain reachable.
          await expect(t.close, label).toBeInViewport();
          await t.create.scrollIntoViewIfNeeded();
          await expect(t.create, label).toBeInViewport();
          await toggle.click();
          await t.close.click();
          await t.confirmation.getByRole('button', { name: 'Discard', exact: true }).click();
          await expect(t.dialog, label).toBeHidden();
        });
      }
    }
    // The Book host's whole-page width at 375 (page-contents-padding.spec.js:285).
    await page.setViewportSize({ width: 375, height: 800 });
    await t.visit('Book');
    await t.open();
    const disclosure = t.dialog.locator('.notes-book-contents-disclosure');
    const widths = [];
    for (const state of ['collapsed', 'expanded', 'collapsed-again']) {
      if (state !== 'collapsed') await disclosure.locator(':scope > summary').click();
      widths.push({ state, ...(await page.evaluate(() => ({ client: document.documentElement.clientWidth, scroll: document.documentElement.scrollWidth }))) });
    }
    console.log('G2 Book New Page 375 widths', JSON.stringify(widths));
    widths.forEach((entry) => expect(entry.scroll, entry.state).toBeLessThanOrEqual(entry.client));
    expect(t.createPosts()).toHaveLength(0);
  });
});
