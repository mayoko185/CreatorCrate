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

// Notes Editor WP02: Markdown source preservation on Project Detail → Related
// Notes → Edit (the CodeMirror pilot), through the built client, the real
// dialog binder's request and the server's persistence. Every comparison is of
// exact strings: what was sent (the request body as the browser encoded it)
// and what the database holds afterwards, never only what the editor shows.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const FIXTURES = {
  'A LF only': '# Title\n\nParagraph one.\nLine two.\n',
  'B CRLF only': '# Title\r\n\r\nParagraph one.\r\nLine two.\r\n',
  'C mixed': '# Mixed\r\nLF line\nCRLF line\r\n\r\nlone CR\rend\n',
  'D leading blank lines': '\n\n\r\nStarts after blank lines\n',
  'E trailing blank lines': 'Body\n\n\n\r\n\r\n',
  'F no final newline': 'No final newline',
  'G multiple final newlines': 'Ends\n\n\n',
  'H tabs and trailing spaces': '\tIndented\twith tabs   \r\nTrailing spaces   \n  \t  \n',
  'I hard breaks': 'Line one  \r\nLine two\\\r\nLine three  \n',
  'J fenced code': '```js\r\nfunction f() {\r\n\tif (x) {\r\n        return 1;   \r\n\t}\r\n}\r\n```\r\n',
  'K empty': '',
  'K2 whitespace only': ' \r\n\t\n ',
  'L untrusted': '</script><script>window.__pwned=1</script>\r\n<!-- x --> </textarea> &amp; "q" \'s\' \\    \u{1F600} ]]> <img src=/__probe/x.png onerror="window.__pwned=2">\r\n',
};
const lf = (value) => value.replace(/\r\n?/g, '\n');
const esc = (value) => JSON.stringify(value);
// WP02-F3 (B): the pilot's refusal of its native fallback (chapter-dialogs.js).
const NATIVE_REFUSAL = 'Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.';

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

async function withProject(page, run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-notes-source-'));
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
    const book = bookService.createBook({ title: 'Lore' });
    const chapter = chapterService.createChapter({ bookId: book.id, title: 'First Chapter' });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const hostPath = `/projects/${project.id}`;

    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const posts = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && /^\/notes\/\d+$/.test(new URL(request.url()).pathname)) posts.push(request);
    });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });

    const dialog = page.locator('#note-edit-dialog');
    const t = {
      app, origin, hostPath, project, chapter, noteService, posts, dialog,
      editor: dialog.locator('#content-editor .cm-content[contenteditable="true"]'),
      title: dialog.locator('[name="title"]'),
      save: dialog.getByRole('button', { name: 'Save', exact: true }),
      close: dialog.getByRole('button', { name: 'Close Edit Page' }),
      undo: dialog.getByRole('toolbar', { name: 'Markdown formatting' }).getByRole('button', { name: 'Undo', exact: true }),
      summary: dialog.locator('[data-dialog-error]'),
      confirmation: page.locator('#app-confirmation-dialog'),
      create: (name, content) => noteService.createNote({
        chapterId: chapter.id, title: name, content, projectIds: [project.id],
      }),
      stored: (note) => noteService.getNote(note.id).content,
      markdown: () => dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.getMarkdown()),
      baselineContent: () => dialog.locator('#note-form').evaluate((form) => JSON.parse(form.querySelector('[data-note-dialog-baseline]').textContent).content),
      // The last request's body, exactly as the browser encoded it.
      lastBody: () => {
        const body = new URLSearchParams(posts.at(-1).postData() || '');
        return { has: body.has('content'), content: body.get('content'), title: body.get('title'), raw: posts.at(-1).postData() };
      },
      visit: async () => {
        await page.goto(origin + hostPath);
        await expect(page.locator('[data-project-related-note-editor][data-project-related-note-editor-bound="true"]')).toBeAttached();
      },
      open: async (note) => {
        await page.locator(`[data-project-related-note-edit="${note.id}"]`).click();
        await expect(dialog).toBeVisible();
        await expect(t.editor).toBeVisible();
        await expect(dialog.locator('#note-form')).toHaveAttribute('action', `/notes/${note.id}`);
      },
      saveAndClose: async () => {
        const before = posts.length;
        await t.save.click();
        await expect(dialog).toBeHidden();
        expect(posts.length).toBe(before + 1);
      },
      atEnd: async (text) => {
        await t.editor.click();
        await page.keyboard.press('Control+End');
        await page.keyboard.insertText(text);
      },
      violations: () => page.evaluate(() => window.__policyViolations),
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

test('WP02: each fixture opens clean, closes without asking, and a title-only save keeps the stored source exactly', async ({ page }) => {
  await withProject(page, async (t) => {
    const notes = Object.entries(FIXTURES).map(([name, source], index) => ({ name, source, note: t.create(`Fixture ${index}`, source) }));
    const response = await page.request.get(t.origin + t.hostPath);
    expect(response.headers()['content-security-policy']).toBe(PRODUCTION_CSP);
    await t.visit();

    for (const { name, source, note } of notes) {
      await test.step(name, async () => {
        // 1. Open and close without changes: the editor holds the LF baseline,
        // nothing is dirty, Close asks nothing and nothing is sent.
        await t.open(note);
        expect(esc(await t.markdown())).toBe(esc(lf(source)));
        expect(esc(await t.baselineContent())).toBe(esc(source));
        await expect(t.undo).toBeDisabled();
        const sent = t.posts.length;
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
        expect(t.posts.length).toBe(sent);
        expect(esc(t.stored(note))).toBe(esc(source));

        // 2. Title-only save: the body is not sent, and the source is kept.
        await t.open(note);
        await t.title.fill(`${note.title} renamed`);
        await t.saveAndClose();
        const body = t.lastBody();
        expect(body.title).toBe(`${note.title} renamed`);
        expect(body.has).toBe(false);
        expect(esc(t.stored(note))).toBe(esc(source));
        expect(t.noteService.getNote(note.id).title).toBe(`${note.title} renamed`);
        // Its revision of the earlier version holds the same exact source.
        const [revision] = t.noteService.listNoteRevisions(note.id);
        expect(esc(t.noteService.getNoteRevision(note.id, revision.id).content)).toBe(esc(source));

        // 10. Reopening after the save: the same LF baseline of the same source.
        await t.open(note);
        expect(esc(await t.markdown())).toBe(esc(lf(source)));
        expect(esc(await t.baselineContent())).toBe(esc(source));
        await t.close.click();
        await expect(t.dialog).toBeHidden();
        await expect(t.confirmation).toBeHidden();
      });
    }

    // Untrusted source stayed text: nothing ran, nothing was blocked.
    expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02: intentional edits save with LF, Undo back to the baseline saves the original, and a second edit saves again', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = FIXTURES['C mixed'];
    const note = t.create('Mixed Page', source);
    await t.visit();

    // 4. Undo back to the editor baseline: clean again, Close asks nothing.
    await t.open(note);
    await t.atEnd('typed');
    expect(await t.markdown()).toBe(`${lf(source)}typed`);
    await page.keyboard.press('Control+z');
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await expect(t.confirmation).toBeHidden();

    // 5. Save after restoring the original body (with a title change): no body sent.
    await t.open(note);
    await t.atEnd('typed again');
    await page.keyboard.press('Control+z');
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    await t.title.fill('Mixed Page restored');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(source));

    // 3. An intentional edit: sent as the editor holds it, LF, whitespace as typed.
    await t.open(note);
    // Typed on the empty line after the source's final newline.
    const added = '\tadded line with trailing spaces   \n\n';
    await t.atEnd(added);
    const edited = `${lf(source)}${added}`;
    expect(esc(await t.markdown())).toBe(esc(edited));
    await t.saveAndClose();
    const body = t.lastBody();
    expect(body.has).toBe(true);
    expect(esc(body.content)).toBe(esc(edited));
    expect(body.raw).not.toMatch(/%0D/i);
    expect(esc(t.stored(note))).toBe(esc(edited));

    // 8. The saved edit is the new baseline: reopen shows it, a title-only
    // save keeps it, and another edit saves again.
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc(edited));
    expect(esc(await t.baselineContent())).toBe(esc(edited));
    await t.title.fill('Mixed Page again');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(edited));
    await t.open(note);
    await t.atEnd('Z');
    await t.saveAndClose();
    expect(esc(t.lastBody().content)).toBe(esc(`${edited}Z`));
    expect(esc(t.stored(note))).toBe(esc(`${edited}Z`));
    // One revision for each save that changed something.
    expect(t.noteService.listNoteRevisions(note.id)).toHaveLength(4);
  });
});

test('WP02: validation failure, retry, network failure and Discard keep the draft and the exact source', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = FIXTURES['D leading blank lines'];
    const note = t.create('Leading Page', source);
    await t.visit();

    // 6. A refused save (server validation, JSON): the dialog, draft and
    // baseline stay; the retry keeps the exact source.
    await t.open(note);
    await t.title.fill('   ');
    await t.save.click();
    await expect(t.summary).toBeVisible();
    await expect(t.dialog).toBeVisible();
    expect(t.lastBody().has).toBe(false);
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    expect(esc(await t.baselineContent())).toBe(esc(source));
    expect(esc(t.stored(note))).toBe(esc(source));
    expect(t.noteService.getNote(note.id).title).toBe('Leading Page');
    await t.title.fill('Leading Page fixed');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(source));

    // A refused save with an edited body keeps that draft exactly, and
    // Discard then restores the saved baseline (validation → Discard → reopen).
    await t.open(note);
    await t.atEnd('draft  \n');
    const draft = `${lf(source)}draft  \n`;
    await t.title.fill('   ');
    await t.save.click();
    await expect(t.summary).toBeVisible();
    expect(esc(t.lastBody().content)).toBe(esc(draft));
    expect(esc(await t.markdown())).toBe(esc(draft));
    expect(esc(t.stored(note))).toBe(esc(source));
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    expect(await t.title.inputValue()).toBe('Leading Page fixed');
    // 7. Discard of edited body and title, then reopen and a title-only save.
    await t.atEnd('discarded');
    await t.title.fill('Discarded title');
    await t.close.click();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    expect(esc(await t.baselineContent())).toBe(esc(source));
    await t.title.fill('After discard');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(source));

    // A network failure before the server: the draft is kept, nothing was
    // written, and the retry keeps the exact source.
    await t.open(note);
    await t.title.fill('After network failure');
    await page.route((url) => url.pathname === `/notes/${note.id}`, (route) => (route.request().method() === 'POST'
      ? route.abort('failed') : route.fallback()), { times: 1 });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('After network failure');
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    expect(esc(t.stored(note))).toBe(esc(source));
    await expect(t.save).toBeEnabled();
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(source));
    expect(t.noteService.getNote(note.id).title).toBe('After network failure');
  });
});

test('WP02: a committed save whose answer was lost reconciles against the exact source, and its read keeps a newer draft', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = FIXTURES['B CRLF only'];
    const note = t.create('CRLF Page', source);
    await t.visit();
    await page.evaluate(() => {
      window.__reconciled = [];
      document.addEventListener('creatorcrate:note-edit-reconciled', (event) => window.__reconciled.push(String(event.detail.noteId)));
    });

    // 9. The server commits a title-only save, its answer is dropped, and the
    // read after it is held while the writer types on.
    await t.open(note);
    await t.title.fill('CRLF Page saved');
    let dropped = false;
    await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
      if (route.request().method() !== 'POST' || dropped) return route.fallback();
      dropped = true;
      await route.fetch();
      return route.abort('connectionreset');
    });
    let releaseRead;
    const readHeld = new Promise((resolve) => { releaseRead = resolve; });
    let readArrived;
    let readSeen = false;
    const arrived = new Promise((resolve) => { readArrived = resolve; });
    await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
      // Only the first read after the save is held (a fallback counts as a use,
      // so no `times`).
      if (readSeen || route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
      readSeen = true;
      readArrived();
      await readHeld;
      return route.fallback();
    });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await arrived;
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc(source));
    expect(t.noteService.getNote(note.id).title).toBe('CRLF Page saved');

    // A newer draft typed while the read is held.
    await t.atEnd('newer');
    releaseRead();
    // The read installs the saved values (exact source) as the baseline, and
    // its saved draft is reconciled; the newer draft stays as typed.
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.baselineContent())).toBe(esc(source));
    expect(esc(await t.markdown())).toBe(esc(`${lf(source)}newer`));
    await expect(t.title).toHaveValue('CRLF Page saved');

    // The newer draft is unsaved: Close asks, and Discard returns to the source.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc(lf(source)));
    await t.close.click();
    await expect(t.confirmation).toBeHidden();
    expect(esc(t.stored(note))).toBe(esc(source));
    expect(await t.violations()).toEqual([]);
  });
});

// WP02-F1 helpers: Related Notes' reconciliation events, a POST the server
// commits whose answer is then lost (with an optional write by another client
// in between), and a read after it held until released.
async function listenForReconciled(page) {
  await page.evaluate(() => {
    window.__reconciled = [];
    document.addEventListener('creatorcrate:note-edit-reconciled', (event) => window.__reconciled.push(String(event.detail.noteId)));
  });
}

async function dropNextAnswer(page, note, { commit = true, between = () => {} } = {}) {
  let used = false;
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    if (route.request().method() !== 'POST' || used) return route.fallback();
    used = true;
    if (commit) await route.fetch();
    between();
    return route.abort(commit ? 'connectionreset' : 'failed');
  });
}

async function holdNextRead(page, note) {
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  let arrived;
  const seen = new Promise((resolve) => { arrived = resolve; });
  let used = false;
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    if (used || route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
    used = true;
    arrived();
    await held;
    return route.fallback();
  });
  return { seen, release };
}

const revisions = (t, note) => t.noteService.listNoteRevisions(note.id).length;

test('WP02-F1 F1: a retry after a lost title-only answer keeps another client’s body, round after round', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Old', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    // The reported case: title-only save, committed, answer dropped, while
    // another client replaces the body.
    await t.open(note);
    await t.title.fill('Renamed');
    await dropNextAnswer(page, note, {
      between: () => t.noteService.updateNote(note.id, { content: '\r\nConcurrent edit  \r\n' }),
    });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    expect(t.lastBody().has).toBe(false);
    expect(t.lastBody().title).toBe('Renamed');
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.baselineContent())).toBe(esc('\r\nConcurrent edit  \r\n'));
    // The untouched old body is replaced by the authoritative one, not left as a draft.
    expect(esc(await t.markdown())).toBe(esc('\nConcurrent edit  \n'));
    await expect(t.title).toHaveValue('Renamed');

    // Save again without touching the Markdown: nothing is overwritten.
    const before = revisions(t, note);
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc('\r\nConcurrent edit  \r\n'));
    expect(t.noteService.getNote(note.id).title).toBe('Renamed');
    // A save that changes nothing writes no revision.
    expect(revisions(t, note)).toBe(before);

    // A second round: reconciled again, retried again.
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc('\nConcurrent edit  \n'));
    await t.title.fill('Renamed twice');
    await dropNextAnswer(page, note, { between: () => t.noteService.updateNote(note.id, { content: 'second\r\nround\r\n' }) });
    await t.save.click();
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id), String(note.id)]);
    expect(esc(await t.markdown())).toBe(esc('second\nround\n'));
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc('second\r\nround\r\n'));

    // An intentional body edit after reconciliation is saved, exactly.
    await t.open(note);
    await t.atEnd('mine  \n');
    await t.saveAndClose();
    expect(esc(t.lastBody().content)).toBe(esc('second\nround\nmine  \n'));
    expect(esc(t.stored(note))).toBe(esc('second\nround\nmine  \n'));
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F1 F1: while the read is pending, a newer title keeps the body refresh; a newer body edit is kept', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Old', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    // A newer title only.
    await t.open(note);
    await t.title.fill('Sent title');
    await dropNextAnswer(page, note, { between: () => t.noteService.updateNote(note.id, { content: 'concurrent\r\n' }) });
    let read = await holdNextRead(page, note);
    await t.save.click();
    await read.seen;
    await t.title.fill('Newer title');
    read.release();
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.baselineContent())).toBe(esc('concurrent\r\n'));
    expect(esc(await t.markdown())).toBe(esc('concurrent\n'));
    await expect(t.title).toHaveValue('Newer title');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Newer title' });
    expect(esc(t.stored(note))).toBe(esc('concurrent\r\n'));
    expect(t.noteService.getNote(note.id).title).toBe('Newer title');

    // A body edit after submission, before the read completes: kept as typed.
    await t.open(note);
    await t.title.fill('Third title');
    await dropNextAnswer(page, note, { between: () => t.noteService.updateNote(note.id, { content: 'other client\r\n' }) });
    read = await holdNextRead(page, note);
    await t.save.click();
    await read.seen;
    await t.atEnd('typed');
    read.release();
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toHaveLength(2);
    expect(esc(await t.baselineContent())).toBe(esc('other client\r\n'));
    expect(esc(await t.markdown())).toBe(esc('concurrent\ntyped'));
    // An intentional edit: still a draft, and Save sends it (last write wins).
    expect(await t.dialog.locator('#note-form').evaluate((element) => element.__creatorCrateNotesEditor.bodyUnchanged())).toBe(false);
    await t.saveAndClose();
    expect(esc(t.lastBody().content)).toBe(esc('concurrent\ntyped'));
    expect(esc(t.stored(note))).toBe(esc('concurrent\ntyped'));
  });
});

test('WP02-F1 F3: a read holding only the LF form of a sent body confirms nothing; an exact one does', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('T', 'old');
    await t.visit();
    await listenForReconciled(page);

    // The reported case: the LF body never reaches the server; another client
    // writes its CRLF form under the same title.
    await t.open(note);
    await t.atEnd('\nnew\nlast');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'old\r\nnew\r\nlast' }) });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    expect(esc(t.lastBody().content)).toBe(esc('old\nnew\nlast'));
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew\r\nlast');
    // The installed read is followed in the same task by its outcome; give it turns.
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    expect(esc(t.stored(note))).toBe(esc('old\r\nnew\r\nlast'));
    expect(esc(await t.markdown())).toBe(esc('old\nnew\nlast'));
    // WP02-F2 (B): the unconfirmed exact write is still owed, so it is no clean
    // draft: Close asks, and Discard returns to the stored source.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    expect(esc(t.stored(note))).toBe(esc('old\r\nnew\r\nlast'));

    // Mixed line endings on the server against an LF body sent: still nothing.
    await t.open(note);
    await t.editor.click();
    await page.keyboard.press('Control+End');
    await page.keyboard.insertText('\nmore');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'old\r\nnew\rlast\nmore' }) });
    await t.save.click();
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew\rlast\nmore');
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();

    // A committed body read back exactly: confirmed.
    await t.open(note);
    await t.atEnd('!');
    await dropNextAnswer(page, note);
    await t.save.click();
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(t.lastBody().content)).toBe(esc('old\nnew\nlast\nmore!'));
    expect(esc(t.stored(note))).toBe(esc('old\nnew\nlast\nmore!'));
    expect(esc(await t.baselineContent())).toBe(esc('old\nnew\nlast\nmore!'));

    // Same title, a different body by another client: not confirmed.
    await t.close.click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    await t.atEnd('?');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'someone else' }) });
    await t.save.click();
    await expect.poll(() => t.baselineContent()).toBe('someone else');
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.markdown())).toBe(esc('old\nnew\nlast\nmore!?'));
    expect(t.stored(note)).toBe('someone else');
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F1 F2: a draft typed while CodeMirror loads survives mounting and is saved exactly', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = '\r\noriginal  \r\n';
    const textarea = t.dialog.locator('[data-notes-editor-source]');
    const cases = [
      ['deletes the first blank line (reported)', async () => { await page.keyboard.press('Control+Home'); await page.keyboard.press('Delete'); }, 'original  \n'],
      ['adds a blank line', async () => { await page.keyboard.press('Control+Home'); await page.keyboard.press('Enter'); }, '\n\noriginal  \n'],
      ['edits body text', async () => { await page.keyboard.press('Control+End'); await page.keyboard.insertText('more'); }, '\noriginal  \nmore'],
      ['edits trailing whitespace', async () => {
        await page.keyboard.press('Control+Home');
        await page.keyboard.press('ArrowDown');
        await page.keyboard.press('End');
        await page.keyboard.press('Backspace');
        await page.keyboard.press('Backspace');
      }, '\noriginal\n'],
      ['leaves it untouched', null, null],
    ];
    const notes = cases.map(([name]) => t.create(name, source));
    await t.visit();

    // The CodeMirror module is a real lazy asset request, held each time.
    const pattern = /\/assets\/notes-editor-codemirror-[^/]+\.js$/;
    let release = null;
    await page.route(pattern, async (route) => {
      await new Promise((resolve) => { release = resolve; });
      return route.fallback();
    });
    // Each open mounts a fresh dialog, but a page loads the module once: reload per case.
    for (const [index, [name, edit, expected]] of cases.entries()) {
      const note = notes[index];
      await t.visit();
      release = null;
      await page.locator(`[data-project-related-note-edit="${note.id}"]`).click();
      await expect(t.dialog).toBeVisible();
      await expect.poll(() => release !== null, { message: name }).toBe(true);
      await expect(textarea).toBeVisible();
      await expect(t.dialog.locator('.cm-editor')).toHaveCount(0);
      // The fallback textarea holds the whole normalized source.
      expect(esc(await textarea.inputValue()), name).toBe(esc('\noriginal  \n'));
      if (edit) {
        await textarea.click();
        await edit();
        expect(esc(await textarea.inputValue()), name).toBe(esc(expected));
      }
      release();
      await expect(t.editor).toBeVisible();
      await expect(textarea).toBeHidden();
      expect(esc(await t.markdown()), name).toBe(esc(expected ?? '\noriginal  \n'));
      const dirty = await t.dialog.locator('#note-form').evaluate((form) => !form.__creatorCrateNotesEditor.bodyUnchanged());
      expect(dirty, name).toBe(Boolean(edit));
      if (!edit) {
        // Untouched: clean, so Close asks nothing; a title save leaves the body.
        await t.title.fill('Untouched renamed');
      }
      await t.saveAndClose();
      const body = t.lastBody();
      expect(body.has, name).toBe(Boolean(edit));
      if (edit) expect(esc(body.content), name).toBe(esc(expected));
      expect(esc(t.stored(note)), name).toBe(esc(expected ?? source));
    }
    await page.unroute(pattern);
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F1 F4: only the request’s own entry list leaves an unchanged body out', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Old', 'old\r\n');
    await t.visit();
    await t.open(note);
    const form = t.dialog.locator('#note-form');
    const formDataContent = () => form.evaluate((element) => new FormData(element).get('content'));

    expect(await formDataContent()).toBe('old\n');
    // A requestSubmit() canceled by a capture listener after the source's own,
    // then FormData read in the same task, more than once.
    const reads = await form.evaluate((element) => {
      const cancel = (event) => { event.preventDefault(); event.stopImmediatePropagation(); };
      element.addEventListener('submit', cancel, true);
      element.requestSubmit(element.ownerDocument.querySelector('button[form="note-form"][data-dialog-submit]'));
      const values = [new FormData(element).get('content'), new FormData(element).get('content')];
      element.removeEventListener('submit', cancel, true);
      return values;
    });
    expect(reads).toEqual(['old\n', 'old\n']);
    expect(await formDataContent()).toBe('old\n');
    expect(t.posts).toHaveLength(0);

    // A failed unchanged-body save, then a body edit and retry.
    await t.title.fill('Renamed');
    await dropNextAnswer(page, note, { commit: false });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Renamed' });
    expect(await formDataContent()).toBe('old\n');
    await t.atEnd('edited');
    await t.saveAndClose();
    expect(esc(t.lastBody().content)).toBe(esc('old\nedited'));
    expect(esc(t.stored(note))).toBe(esc('old\nedited'));

    // Reopened: ordinary reads are whole again, an unchanged save omits.
    await t.open(note);
    expect(await formDataContent()).toBe('old\nedited');
    await t.title.fill('Renamed again');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    await t.open(note);
    expect(await formDataContent()).toBe('old\nedited');
    expect(esc(t.stored(note))).toBe(esc('old\nedited'));
    expect(await t.violations()).toEqual([]);
  });
});

// WP02-F3 (B) revises this WP02-F1 test: the pilot's forced native fallback
// used to POST once with the untouched body left out. It is now refused: no
// POST, the dialog and draft stay, and the stored source is untouched.
test('WP02-F1 native fallback: without fetch, the Save is refused and nothing is posted', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Old', 'a\nb\n');
    await t.visit();
    await t.open(note);
    await page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
    await t.title.fill('Native rename');
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await page.waitForTimeout(400);
    expect(t.posts).toHaveLength(0);
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Native rename');
    expect(esc(t.stored(note))).toBe(esc('a\nb\n'));
    expect(t.noteService.getNote(note.id).title).toBe('Old');
  });
});

// WP04A-1: Page Detail's Edit Page moved to CodeMirror (it was Toast UI when
// this test was written); a title-only save there now leaves the body out.
// The direct /notes/:id/edit form used to keep Toast UI, which sent its own
// Markdown (final line break dropped). WP04A-4 moved it to CodeMirror and
// WP04B removed Toast UI, so it too leaves an unchanged body out and keeps
// the stored source exactly.
test('WP04A-1 / WP04B: Page Detail’s Edit Page and the direct /edit form both leave an unchanged body out', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Toast Page', 'Toast body\r\n');
    await page.goto(`${t.origin}/notes/${note.id}`);
    await page.locator('.page-heading [data-dialog-open="note-edit-dialog"]').click();
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeVisible();
    await expect(t.dialog.locator('.cm-editor')).toHaveCount(1);
    await expect(t.dialog.locator('.toastui-editor-defaultUI')).toHaveCount(0);
    expect(await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.preservesSource)).toBe(true);
    await t.title.fill('Toast Page renamed');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Toast Page renamed' });
    expect(esc(t.stored(note))).toBe(esc('Toast body\r\n'));

    await page.goto(`${t.origin}/notes/${note.id}/edit`);
    await expect(t.dialog).toBeVisible();
    await expect(t.editor).toBeVisible();
    await expect(t.dialog.locator('.cm-editor')).toHaveCount(1);
    await expect(t.dialog.locator('[class*="toastui"], .ProseMirror')).toHaveCount(0);
    expect(await t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.preservesSource)).toBe(true);
    await t.title.fill('Toast Page direct');
    await t.save.click();
    await expect(t.dialog).toBeHidden();
    await expect.poll(() => new URL(page.url()).pathname).toBe(`/notes/${note.id}`);
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Toast Page direct' });
    expect(esc(t.stored(note))).toBe(esc('Toast body\r\n'));
    expect(t.noteService.getNote(note.id).title).toBe('Toast Page direct');
  });
});

// WP02-F2 helpers: the editor's dirty state as the guard reads it, and the
// outstanding exact write the editor holds (null when none).
const dirtyNow = (t) => t.dialog.locator('#note-form').evaluate((form) => !form.__creatorCrateNotesEditor.bodyUnchanged());
const outstandingNow = (t) => t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.outstandingExactWrite?.() ?? null);

test('WP02-F2 A: an Undo made while the reconciliation read is pending survives it, and is saved', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Undo Page', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    // The reported case: "old\nsent" committed, answer dropped, read held, Undo.
    await t.open(note);
    await t.atEnd('sent');
    expect(esc(await t.markdown())).toBe(esc('old\nsent'));
    await dropNextAnswer(page, note);
    const read = await holdNextRead(page, note);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await read.seen;
    expect(esc(t.lastBody().content)).toBe(esc('old\nsent'));
    expect(esc(t.stored(note))).toBe(esc('old\nsent'));
    await t.undo.click();
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    read.release();
    // The committed write is reconciled and becomes the saved baseline ...
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.baselineContent())).toBe(esc('old\nsent'));
    // ... while the newer local Undo stays visible and unsaved.
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    expect(await dirtyNow(t)).toBe(true);
    expect(await outstandingNow(t)).toBeNull();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\n' });
    expect(esc(t.stored(note))).toBe(esc('old\n'));

    // A second round: a title reverted while the read is pending is kept too,
    // and the untouched body still follows the authoritative read.
    await t.open(note);
    await t.title.fill('Sent title');
    await dropNextAnswer(page, note, { between: () => t.noteService.updateNote(note.id, { content: 'concurrent\r\n' }) });
    const second = await holdNextRead(page, note);
    await t.save.click();
    await second.seen;
    expect(t.lastBody().has).toBe(false);
    await t.title.fill('Undo Page');
    second.release();
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toHaveLength(2);
    expect(esc(await t.baselineContent())).toBe(esc('concurrent\r\n'));
    expect(esc(await t.markdown())).toBe(esc('concurrent\n'));
    await expect(t.title).toHaveValue('Undo Page');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Undo Page' });
    expect(esc(t.stored(note))).toBe(esc('concurrent\r\n'));
    expect(t.noteService.getNote(note.id).title).toBe('Undo Page');
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F2 B: an unconfirmed LF write over an equivalent CRLF source stays outstanding until a retry saves it exactly', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('T', 'old');
    await t.visit();
    await listenForReconciled(page);

    // The reported case: aborted before the server; another client writes CRLF.
    await t.open(note);
    await t.atEnd('\nnew\nlast');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'old\r\nnew\r\nlast' }) });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew\r\nlast');
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    // Not clean: the exact write is still owed.
    expect(esc(await t.markdown())).toBe(esc('old\nnew\nlast'));
    expect(await outstandingNow(t)).toBe('old\nnew\nlast');
    expect(await dirtyNow(t)).toBe(true);

    // A retry that fails again keeps it outstanding and sends it again.
    await dropNextAnswer(page, note, { commit: false });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect.poll(() => t.posts.length).toBe(2);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\nnew\nlast' });
    await page.waitForTimeout(300);
    expect(await outstandingNow(t)).toBe('old\nnew\nlast');
    expect(esc(t.stored(note))).toBe(esc('old\r\nnew\r\nlast'));

    // Retried without editing: the exact LF source is sent and stored.
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\nnew\nlast' });
    expect(esc(t.stored(note))).toBe(esc('old\nnew\nlast'));
    // Reopened: clean, nothing outstanding, a title-only save omits the body.
    await t.open(note);
    expect(await outstandingNow(t)).toBeNull();
    expect(await dirtyNow(t)).toBe(false);
    await t.title.fill('T2');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc('old\nnew\nlast'));

    // Mixed endings by another client, then Discard: intent cleared, the
    // authoritative source restored and kept by the next save.
    await t.open(note);
    await t.atEnd('\nmore');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'old\r\nnew\rlast\nmore' }) });
    await t.save.click();
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew\rlast\nmore');
    await page.waitForTimeout(300);
    expect(await outstandingNow(t)).toBe('old\nnew\nlast\nmore');
    expect(await dirtyNow(t)).toBe(true);
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    await t.open(note);
    expect(await outstandingNow(t)).toBeNull();
    expect(await dirtyNow(t)).toBe(false);
    expect(esc(await t.markdown())).toBe(esc('old\nnew\nlast\nmore'));
    await t.title.fill('T3');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc('old\r\nnew\rlast\nmore'));

    // A newer body edit supersedes the outstanding write: the new draft is sent.
    await t.open(note);
    await t.atEnd('!');
    await dropNextAnswer(page, note, { commit: false, between: () => t.noteService.updateNote(note.id, { content: 'old\r\nnew\rlast\r\nmore!' }) });
    await t.save.click();
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew\rlast\r\nmore!');
    await page.waitForTimeout(300);
    expect(await outstandingNow(t)).toBe('old\nnew\nlast\nmore!');
    await t.atEnd('?');
    expect(await outstandingNow(t)).toBeNull();
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\nnew\nlast\nmore!?' });
    expect(esc(t.stored(note))).toBe(esc('old\nnew\nlast\nmore!?'));
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F2 C: a request that never reached dispatch is never reconciled, and a normal retry then saves', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Unchanged', 'a\r\nb\r\n');
    await t.visit();
    await listenForReconciled(page);
    const gets = [];
    page.on('request', (request) => {
      if (request.method() === 'GET' && request.resourceType() === 'fetch' && new URL(request.url()).pathname === `/notes/${note.id}`) gets.push(request);
    });
    const failures = [
      ['URLSearchParams construction', () => {
        const Original = window.URLSearchParams;
        window.URLSearchParams = function Failing() { window.URLSearchParams = Original; throw new Error('injected'); };
      }],
      ['FormData construction', () => {
        const Original = window.FormData;
        window.FormData = function Failing() { window.FormData = Original; throw new Error('injected'); };
      }],
      ['request shaping', () => {
        const editor = document.querySelector('#note-form').__creatorCrateNotesEditor;
        const original = editor.prepareSubmission;
        editor.prepareSubmission = () => { editor.prepareSubmission = original; throw new Error('injected'); };
      }],
      ['synchronous fetch throw', () => {
        const original = window.fetch;
        window.fetch = (...args) => {
          if (args[1]?.method === 'POST') { window.fetch = original; throw new TypeError('injected'); }
          return original(...args);
        };
      }],
    ];
    await t.open(note);
    // Opening reads the Page's form; only reads after a save count from here.
    gets.length = 0;
    for (const [name, inject] of failures) {
      await test.step(name, async () => {
        await page.evaluate(inject);
        await t.save.click();
        await expect(t.summary).toBeVisible();
        await expect(t.summary).not.toContainText('Could not confirm');
        await page.waitForTimeout(400);
        expect(t.posts, name).toHaveLength(0);
        expect(gets, name).toHaveLength(0);
        expect(await page.evaluate(() => window.__reconciled), name).toEqual([]);
        await expect(t.dialog).toBeVisible();
        await expect(t.save).toBeEnabled();
        expect(esc(await t.markdown())).toBe(esc('a\nb\n'));
      });
    }
    // A failure with an outstanding exact write keeps it: dispatched and lost, then undispatched.
    await t.atEnd('c');
    await dropNextAnswer(page, note, { commit: false });
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await expect.poll(() => gets.length).toBe(1);
    await page.waitForTimeout(300);
    expect(await outstandingNow(t)).toBe('a\nb\nc');
    await page.evaluate(failures[0][1]);
    await t.save.click();
    await page.waitForTimeout(300);
    expect(t.posts).toHaveLength(1);
    expect(gets).toHaveLength(1);
    expect(await outstandingNow(t)).toBe('a\nb\nc');
    // A normal retry is dispatched once and saves.
    await t.saveAndClose();
    expect(t.posts).toHaveLength(2);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'a\nb\nc' });
    expect(esc(t.stored(note))).toBe(esc('a\nb\nc'));
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    expect(await t.violations()).toEqual([]);
  });
});
// WP02-F3 (B) revises this WP02-F2 D test: earlier and later cancellation and
// whole ordinary FormData reads are kept; the permitted native submission that
// used to POST once is now refused (zero POSTs), and Save recovers with fetch.
test('WP02-F2 D: the native fallback respects later and earlier submit cancellation, and is refused', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Native', 'a\r\nb\n');
    await t.visit();
    await t.open(note);
    await page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
    await t.title.fill('Native rename');
    const form = t.dialog.locator('#note-form');
    const submitCanceled = (capture) => form.evaluate((element, useCapture) => {
      const cancel = (event) => event.preventDefault();
      element.addEventListener('submit', cancel, useCapture);
      const submitter = element.ownerDocument.querySelector('button[form="note-form"][data-dialog-submit]');
      element.requestSubmit(submitter);
      element.removeEventListener('submit', cancel, useCapture);
      // Ordinary reads after the canceled submission are whole.
      return [new FormData(element).get('content'), new FormData(element).get('title')];
    }, capture);

    expect(await submitCanceled(false)).toEqual(['a\nb\n', 'Native rename']);
    expect(await submitCanceled(true)).toEqual(['a\nb\n', 'Native rename']);
    await page.waitForTimeout(500);
    expect(t.posts).toHaveLength(0);
    await expect(t.dialog).toBeVisible();
    expect(esc(t.stored(note))).toBe(esc('a\r\nb\n'));

    // An uncanceled native submission: refused, zero POSTs, reads whole.
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await page.waitForTimeout(400);
    expect(t.posts).toHaveLength(0);
    expect(await form.evaluate((element) => [new FormData(element).get('content'), new FormData(element).get('content')]))
      .toEqual(['a\nb\n', 'a\nb\n']);
    expect(esc(t.stored(note))).toBe(esc('a\r\nb\n'));

    // fetch restored in place: a normal async save is unaffected.
    await page.evaluate(() => { window.fetch = window.__savedFetch; });
    await t.saveAndClose();
    expect(t.posts).toHaveLength(1);
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Native rename' });
    expect(esc(t.stored(note))).toBe(esc('a\r\nb\n'));
    expect(await t.violations()).toEqual([]);
  });
});

// WP02-F3 helpers: whether the body differs from a write whose outcome is
// unknown, and a read whose answer is taken from the server at once and held.
const unresolvedNow = (t) => t.dialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.bodyUnresolved?.() ?? null);

async function holdNextReadAnswer(page, note) {
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  let arrived;
  const seen = new Promise((resolve) => { arrived = resolve; });
  let used = false;
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    if (used || route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
    used = true;
    const response = await route.fetch();
    arrived();
    await held;
    return route.fulfill({ response });
  });
  return { seen, release };
}

async function failNextRead(page, note) {
  let used = false;
  let failed;
  const done = new Promise((resolve) => { failed = resolve; });
  await page.route((url) => url.pathname === `/notes/${note.id}`, async (route) => {
    if (used || route.request().method() !== 'GET' || route.request().resourceType() !== 'fetch') return route.fallback();
    used = true;
    await route.abort('failed');
    failed();
  });
  // An object, so awaiting this call does not wait for the read itself.
  return { done };
}

const revisionContents = (t, note) => t.noteService.listNoteRevisions(note.id)
  .map((revision) => t.noteService.getNoteRevision(note.id, revision.id).content);

test('WP02-F3 A: an Undo retried while the reconciliation read is held is sent and stored exactly', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Undo Page', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    await t.open(note);
    await t.atEnd('sent');
    expect(esc(await t.markdown())).toBe(esc('old\nsent'));
    await dropNextAnswer(page, note);
    const read = await holdNextRead(page, note);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await read.seen;
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\nsent' });
    expect(esc(t.stored(note))).toBe(esc('old\nsent'));

    // Undo, and Save before the read is released.
    await t.undo.click();
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    expect(esc(await t.baselineContent())).toBe(esc('old\r\n'));
    expect(await outstandingNow(t)).toBeNull();
    expect(await unresolvedNow(t)).toBe(true);
    expect(await dirtyNow(t)).toBe(true);
    await t.saveAndClose();
    expect(t.posts).toHaveLength(2);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\n', title: 'Undo Page' });
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    // The earlier read, released now, has lost its turn: nothing it holds is adopted.
    read.release();
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    expect(revisionContents(t, note)).toEqual(expect.arrayContaining(['old\r\n', 'old\nsent']));

    // Reopened: the saved Undo, clean, nothing unresolved; a title-only save omits.
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    expect(esc(await t.baselineContent())).toBe(esc('old\n'));
    expect(await unresolvedNow(t)).toBe(false);
    expect(await dirtyNow(t)).toBe(false);
    await t.title.fill('Undo Page renamed');
    await t.saveAndClose();
    expect(t.lastBody().has).toBe(false);
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F3 A: after a failed read, an undispatched retry keeps the Undo owed, and the next retry stores it', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Undo Page', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    await t.open(note);
    await t.atEnd('sent');
    await dropNextAnswer(page, note);
    const { done: readFailed } = await failNextRead(page, note);
    await t.save.click();
    await expect(t.summary).toContainText('Could not confirm whether the Page was saved.');
    await readFailed;
    await page.waitForTimeout(300);
    expect(esc(t.stored(note))).toBe(esc('old\nsent'));
    expect(esc(await t.baselineContent())).toBe(esc('old\r\n'));
    expect(await page.evaluate(() => window.__reconciled)).toEqual([]);

    await t.undo.click();
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    expect(await dirtyNow(t)).toBe(true);
    // The guard counts it as unsaved: Close asks; its cancel returns to it.
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.locator('[data-app-dialog-confirmation-cancel]').click();
    await expect(t.confirmation).toBeHidden();
    await expect(t.dialog).toBeVisible();

    // A retry that fails before dispatch sends nothing and settles nothing.
    await page.evaluate(() => {
      const Original = window.URLSearchParams;
      window.URLSearchParams = function Failing() { window.URLSearchParams = Original; throw new Error('injected'); };
    });
    await t.save.click();
    await page.waitForTimeout(400);
    expect(t.posts).toHaveLength(1);
    expect(await unresolvedNow(t)).toBe(true);
    expect(await dirtyNow(t)).toBe(true);
    expect(esc(await t.markdown())).toBe(esc('old\n'));

    await t.saveAndClose();
    expect(t.posts).toHaveLength(2);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\n' });
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F3 A: repeated lost saves stay unresolved until the newest read; a stale earlier read adopts nothing', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Undo Page', 'old\r\n');
    await t.visit();
    await listenForReconciled(page);

    await t.open(note);
    await t.atEnd('sent');
    await dropNextAnswer(page, note);
    // Its answer taken at once ("old\nsent"), then held: a stale answer later.
    const stale = await holdNextReadAnswer(page, note);
    await t.save.click();
    await stale.seen;
    await t.undo.click();
    expect(await dirtyNow(t)).toBe(true);

    // The retry commits too, and its answer is lost as well.
    await dropNextAnswer(page, note);
    await t.save.click();
    await expect.poll(() => t.posts.length).toBe(2);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\n' });
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    // The newer read installs "old\n" exactly: the retry is reconciled, clean.
    await expect.poll(() => page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    expect(esc(await t.baselineContent())).toBe(esc('old\n'));
    expect(await unresolvedNow(t)).toBe(false);
    expect(await outstandingNow(t)).toBeNull();
    expect(await dirtyNow(t)).toBe(false);

    // The stale read is released: it has lost its turn.
    stale.release();
    await page.waitForTimeout(500);
    expect(esc(await t.baselineContent())).toBe(esc('old\n'));
    expect(esc(await t.markdown())).toBe(esc('old\n'));
    expect(await page.evaluate(() => window.__reconciled)).toEqual([String(note.id)]);
    await t.title.fill('After stale');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'After stale' });
    expect(esc(t.stored(note))).toBe(esc('old\n'));
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F3 A: Discard while a lost write is unresolved shows the saved Page once read', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Undo Page', 'old\r\n');
    await t.visit();
    await t.open(note);
    await t.atEnd('sent');
    await dropNextAnswer(page, note);
    const read = await holdNextRead(page, note);
    await t.save.click();
    await read.seen;
    await t.undo.click();
    await t.close.click();
    await expect(t.confirmation).toBeVisible();
    await t.confirmation.getByRole('button', { name: 'Discard' }).click();
    await expect(t.dialog).toBeHidden();
    read.release();
    await page.waitForTimeout(500);
    expect(t.posts).toHaveLength(1);
    expect(esc(t.stored(note))).toBe(esc('old\nsent'));
    await t.open(note);
    expect(esc(await t.markdown())).toBe(esc('old\nsent'));
    expect(await unresolvedNow(t)).toBe(false);
    expect(await dirtyNow(t)).toBe(false);
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F3 B: a trusted nested requestSubmit and a synthetic submit post nothing and leave FormData whole', async ({ page }) => {
  await withProject(page, async (t) => {
    const note = t.create('Native', 'old\r\n');
    await t.visit();
    await t.open(note);
    await page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
    const form = t.dialog.locator('#note-form');

    // The reported case: requestSubmit() with the real Save inside a formdata
    // listener, then two ordinary FormData reads in the same task.
    const nested = await form.evaluate((element) => {
      const submitter = element.ownerDocument.querySelector('button[form="note-form"][data-dialog-submit]');
      const submits = [];
      const onSubmit = (event) => submits.push({ trusted: event.isTrusted, canceled: event.defaultPrevented });
      element.addEventListener('submit', onSubmit);
      let entered = false;
      const onFormdata = () => {
        if (entered) return;
        entered = true;
        element.requestSubmit(submitter);
      };
      element.addEventListener('formdata', onFormdata);
      const outer = new FormData(element).get('content');
      element.removeEventListener('formdata', onFormdata);
      const reads = [new FormData(element).get('content'), new FormData(element).get('content')];
      element.removeEventListener('submit', onSubmit);
      return { outer, reads, submits };
    });
    expect(nested.outer).toBe('old\n');
    expect(nested.reads).toEqual(['old\n', 'old\n']);

    // An uncanceled synthetic submit: refused, reads whole.
    const synthetic = await form.evaluate((element) => {
      const submitter = element.ownerDocument.querySelector('button[form="note-form"][data-dialog-submit]');
      const event = new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter });
      element.dispatchEvent(event);
      return { canceled: event.defaultPrevented, reads: [new FormData(element).get('content'), new FormData(element).get('content')] };
    });
    expect(synthetic).toEqual({ canceled: true, reads: ['old\n', 'old\n'] });
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await expect(t.summary).not.toContainText('Could not confirm');
    await page.waitForTimeout(500);
    expect(t.posts).toHaveLength(0);
    await expect(t.dialog).toBeVisible();
    expect(esc(t.stored(note))).toBe(esc('old\r\n'));
    // Later reads stay whole across tasks too.
    expect(await form.evaluate((element) => new FormData(element).get('content'))).toBe('old\n');
    expect(await t.violations()).toEqual([]);
  });
});

test('WP02-F3 B: without fetch, Save fails safely with the draft, baseline and exact intent kept, then recovers', async ({ page }) => {
  await withProject(page, async (t) => {
    const untouched = t.create('Mixed', '# Mixed\r\nLF line\nlone CR\rend\n');
    const owed = t.create('Owed', 'old');
    await t.visit();
    const removeFetch = () => page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
    const restoreFetch = () => page.evaluate(() => { window.fetch = window.__savedFetch; });
    const form = t.dialog.locator('#note-form');

    // An untouched mixed-ending body: refused, clean, nothing posted.
    await t.open(untouched);
    await removeFetch();
    await t.title.fill('Mixed renamed');
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await expect(t.summary).not.toContainText('Could not confirm');
    await page.waitForTimeout(300);
    expect(t.posts).toHaveLength(0);
    expect(esc(await t.markdown())).toBe(esc('# Mixed\nLF line\nlone CR\nend\n'));
    expect(esc(await t.baselineContent())).toBe(esc('# Mixed\r\nLF line\nlone CR\rend\n'));
    expect(await dirtyNow(t)).toBe(false);
    // An intentional edit: refused, kept, dirty.
    await t.atEnd('edited');
    await t.save.click();
    await page.waitForTimeout(300);
    expect(t.posts).toHaveLength(0);
    expect(esc(await t.markdown())).toBe(esc('# Mixed\nLF line\nlone CR\nend\nedited'));
    await expect(t.title).toHaveValue('Mixed renamed');
    expect(await dirtyNow(t)).toBe(true);
    expect(esc(t.stored(untouched))).toBe(esc('# Mixed\r\nLF line\nlone CR\rend\n'));
    // fetch restored: the normal Save sends the edit exactly.
    await restoreFetch();
    await t.saveAndClose();
    expect(t.posts).toHaveLength(1);
    expect(t.lastBody()).toMatchObject({ has: true, content: '# Mixed\nLF line\nlone CR\nend\nedited', title: 'Mixed renamed' });
    expect(esc(t.stored(untouched))).toBe(esc('# Mixed\nLF line\nlone CR\nend\nedited'));

    // An outstanding exact write survives a refused attempt, in a replaced dialog.
    await t.open(owed);
    await t.atEnd('\nnew');
    await dropNextAnswer(page, owed, { commit: false, between: () => t.noteService.updateNote(owed.id, { content: 'old\r\nnew' }) });
    await t.save.click();
    await expect.poll(() => t.baselineContent()).toBe('old\r\nnew');
    await page.waitForTimeout(300);
    expect(await outstandingNow(t)).toBe('old\nnew');
    await removeFetch();
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await page.waitForTimeout(300);
    expect(t.posts).toHaveLength(2);
    expect(await outstandingNow(t)).toBe('old\nnew');
    expect(await dirtyNow(t)).toBe(true);
    expect(await form.evaluate((element) => [new FormData(element).get('content'), new FormData(element).get('content')]))
      .toEqual(['old\nnew', 'old\nnew']);
    await restoreFetch();
    await t.saveAndClose();
    expect(t.posts).toHaveLength(3);
    expect(t.lastBody()).toMatchObject({ has: true, content: 'old\nnew' });
    expect(esc(t.stored(owed))).toBe(esc('old\nnew'));

    // Reopened: async save as usual.
    await t.open(untouched);
    await t.title.fill('Mixed again');
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: false, title: 'Mixed again' });
    expect(await t.violations()).toEqual([]);
  });
});

// WP04A-1-F1 revises this WP04A-1 test: Page Detail's Edit Page (now
// CodeMirror) no longer keeps its native fallback. Like the pilot, it refuses
// native submission (the browser's own form encoding would send an edited LF
// body as CRLF): nothing is posted and the draft is kept, and once fetch is back
// the retry saves exactly. A deferred Toast UI host (Chapter → New Page) and an
// unrelated dialog kept their native fallback. WP04A-2 and WP04A-4 migrated
// both New Page hosts, and WP04B removed Toast UI: every Notes form refuses
// the same way, while an unrelated dialog keeps its native fallback.
test('WP02-F3 B / WP04A-1-F1 / WP04B: every Notes form refuses native submission; unrelated dialogs keep theirs', async ({ page }) => {
  await withProject(page, async (t) => {
    const source = 'Toast body\r\n\tkept  \n';
    const edited = 'Toast body\n\tkept  \nmore';
    const note = t.create('Toast Page', source);
    const chapterPosts = [];
    const createPosts = [];
    page.on('request', (request) => {
      if (request.method() !== 'POST') return;
      const { pathname } = new URL(request.url());
      if (pathname === `/notes/chapters/${t.chapter.id}`) chapterPosts.push(request);
      if (pathname === '/notes') createPosts.push(request);
    });
    const navigations = [];
    let watching = false;
    page.on('framenavigated', (frame) => { if (watching && frame === page.mainFrame()) navigations.push(frame.url()); });

    await page.goto(`${t.origin}/notes/${note.id}`);
    watching = true;
    await page.locator('.page-heading [data-dialog-open="note-edit-dialog"]').click();
    await expect(t.editor).toBeVisible();
    await page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
    // Title-only: refused, nothing posted, the untouched body stays exact.
    await t.title.fill('Toast native');
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await page.waitForTimeout(400);
    expect(t.posts).toHaveLength(0);
    await expect(t.dialog).toBeVisible();
    await expect(t.title).toHaveValue('Toast native');
    expect(t.noteService.getNote(note.id).title).toBe('Toast Page');
    expect(esc(t.stored(note))).toBe(esc(source));
    // A changed body: refused too, kept exactly as typed (LF), never CRLF-encoded.
    await t.atEnd('more');
    await t.save.click();
    await expect(t.summary).toContainText(NATIVE_REFUSAL);
    await page.waitForTimeout(400);
    expect(t.posts).toHaveLength(0);
    expect(esc(await t.markdown())).toBe(esc(edited));
    expect(navigations).toEqual([]);
    // Fetch back: the retry sends the kept draft as exact LF, in place.
    await page.evaluate(() => { window.fetch = window.__savedFetch; });
    await t.saveAndClose();
    expect(t.lastBody()).toMatchObject({ has: true, content: edited, title: 'Toast native' });
    expect(esc(t.stored(note))).toBe(esc(edited));
    expect(navigations).toEqual([]);
    watching = false;

    // WP04A-2: Chapter → New Page is migrated, so it refuses the same way.
    await page.goto(`${t.origin}/notes/chapters/${t.chapter.id}`);
    await page.locator('.page-heading [data-dialog-open="note-create-dialog"]').first().click();
    const createDialog = page.locator('#note-create-dialog');
    await expect(createDialog.locator('.cm-editor')).toBeVisible();
    await expect(createDialog.locator('.toastui-editor-defaultUI')).toHaveCount(0);
    expect(await createDialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.refusesNativeSubmission)).toBe(true);
    await page.evaluate(() => { delete window.fetch; window.fetch = undefined; });
    await createDialog.locator('[name="title"]').fill('Refused New Page');
    await createDialog.locator('[data-dialog-submit]').first().click();
    await expect(createDialog.locator('[data-dialog-error-text]')).toHaveText(NATIVE_REFUSAL);
    await expect(createDialog).toBeVisible();
    expect(createPosts).toHaveLength(0);

    // Formerly the deferred Toast UI host: the direct /notes/new form is
    // CodeMirror's (WP04A-4) and, with script running, refuses the same way.
    // Its no-script native submission is covered by notes-standalone-editor.
    await page.goto(`${t.origin}/notes/new?chapterId=${t.chapter.id}`);
    await expect(createDialog.locator('.cm-editor')).toBeVisible();
    await expect(createDialog.locator('[class*="toastui"], .ProseMirror')).toHaveCount(0);
    expect(await createDialog.locator('#note-form').evaluate((form) => form.__creatorCrateNotesEditor.refusesNativeSubmission)).toBe(true);
    await page.evaluate(() => { delete window.fetch; window.fetch = undefined; });
    await createDialog.locator('[name="title"]').fill('Native New Page');
    await createDialog.locator('[data-dialog-submit]').first().click();
    await expect(createDialog.locator('[data-dialog-error-text]')).toHaveText(NATIVE_REFUSAL);
    await page.waitForTimeout(400);
    await expect(createDialog).toBeVisible();
    await expect(createDialog.locator('[name="title"]')).toHaveValue('Native New Page');
    expect(createPosts).toHaveLength(0);
    expect(t.noteService.listNotesForChapter(t.chapter.id).map((entry) => entry.title)).not.toContain('Native New Page');
    expect(t.noteService.listNotesForChapter(t.chapter.id).map((entry) => entry.title)).not.toContain('Refused New Page');

    await page.goto(`${t.origin}/notes/chapters/${t.chapter.id}`);
    await page.locator('[data-dialog-open="chapter-edit-dialog"]').first().click();
    const chapterDialog = page.locator('#chapter-edit-dialog');
    await expect(chapterDialog).toBeVisible();
    await page.evaluate(() => { delete window.fetch; window.fetch = undefined; });
    await chapterDialog.locator('[name="title"]').fill('Native Chapter');
    await Promise.all([page.waitForNavigation(), chapterDialog.locator('[data-dialog-submit]').first().click()]);
    expect(chapterPosts).toHaveLength(1);
    expect(t.app.locals.chapterService.getChapter(t.chapter.id).title).toBe('Native Chapter');
  });
});
