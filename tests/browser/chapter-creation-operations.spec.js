import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';

// ID-07.1b — Chapter creation through the shared creation controller on the
// two maintained surfaces: Book Detail's New Chapter dialog and the standalone
// New Chapter form (/notes/books/:id/chapters/new). Each keyed submission
// creates at most one Chapter (and one Book contents entry), and a lost answer
// keeps the operation and the draft until the identical retry resolves it.

const sessionKey = (bookId) => `notes:chapters:book:${bookId}`;

// While `control.drop` is set, every POST of New Chapter is answered by
// dropping the connection after the route ran (the Chapter committed, the
// browser never hears about it). It stays set until cleared, because Chromium
// itself resends a POST once when its reused connection is reset (same
// Idempotency-Key, so a replay).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.drop && req.method === 'POST' && /^\/notes\/books\/\d+\/chapters$/.test(req.path)) {
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
      res.redirect = destroy;
    }
    next();
  });
  return router;
}

async function withApp(run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id071b-browser-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot); fs.mkdirSync(appDataRoot);
  const db = openDatabase(path.join(root, 'test.db'));
  const control = { drop: false };
  let server;
  try {
    runMigrations(db, fileURLToPath(new URL('../../migrations', import.meta.url)));
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot, authState: { csrfPepper }, creationOperationIntegrationRouter: responseDropper(control),
    });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    await run({ origin: `http://127.0.0.1:${server.address().port}`, app, db, control });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const chaptersTitled = (db, title) => db.prepare('SELECT * FROM chapters WHERE title = ?').all(title);
const contentsFor = (db, chapterId) => db.prepare("SELECT COUNT(*) FROM book_contents WHERE item_type = 'chapter' AND item_id = ?").pluck().get(chapterId);
const receipts = (db) => db.prepare(`SELECT operation_id, state, target_scope FROM creation_operations
  WHERE operation_type = 'notes.chapter.create' ORDER BY issued_at, operation_id`).all();
const identityOf = (db, chapterId) => db.prepare('SELECT operation_id FROM chapter_creation_operations WHERE chapter_id = ?').pluck().get(chapterId);
const createButton = (dialog) => dialog.getByRole('button', { name: 'Create', exact: true });

function trackChapterPosts(page) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && /^\/notes\/books\/\d+\/chapters$/.test(new URL(request.url()).pathname)) {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

async function waitForDiscovery(page, bookId) {
  await page.waitForFunction((key) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(key)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, sessionKey(bookId));
}

test('Book Detail New Chapter: keyed creation, then a lost answer resolved by Create without a second Chapter', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, app, db, control }) => {
    const book = app.locals.bookService.createBook({ title: 'Keyed Book' });
    await page.goto(`${origin}/notes/books/${book.id}`);
    await page.waitForFunction(() => {
      const state = document.getElementById('chapter-create-dialog')?.__creatorCrateAppDialogState;
      return state?.chapterDialogBound === true && Boolean(state.creation);
    });
    await waitForDiscovery(page, book.id);
    const posts = trackChapterPosts(page);
    const dialog = page.locator('#chapter-create-dialog');
    const trigger = page.locator('.page-heading [data-dialog-open="chapter-create-dialog"]');
    const feedback = page.locator('[data-dialog-feedback]');

    await trigger.click();
    await dialog.locator('[name="title"]').fill('Keyed Chapter');
    await createButton(dialog).click();
    await expect(dialog).toBeHidden();
    await expect(feedback).toContainText('Chapter “Keyed Chapter” created.');
    const [created] = chaptersTitled(db, 'Keyed Chapter');
    await expect(feedback.getByRole('link', { name: 'View Chapter' })).toHaveAttribute('href', `/notes/chapters/${created.id}`);
    // Book contents refreshed in place with the new Chapter.
    await expect(page.locator('.notes-book-nav-chapter-title', { hasText: 'Keyed Chapter' }).first()).toBeVisible();
    await expect(page).toHaveURL(`${origin}/notes/books/${book.id}`);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed', target_scope: `book:${book.id}` })]);
    expect(identityOf(db, created.id)).toBe(receipts(db)[0].operation_id);
    expect(contentsFor(db, created.id)).toBe(1);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);

    // Lost answer: the Chapter commits, the browser hears nothing.
    control.drop = true;
    await trigger.click();
    await dialog.locator('[name="title"]').fill('Lost Answer Chapter');
    await createButton(dialog).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    expect(chaptersTitled(db, 'Lost Answer Chapter')).toHaveLength(1);
    await expect(dialog.locator('[data-dialog-error-text]')).not.toContainText('Could not confirm whether the Chapter was created');
    await expect(dialog.locator('[name="title"]')).toHaveValue('Lost Answer Chapter');
    // Create again resends the identical original under its key; nothing new.
    control.drop = false;
    await createButton(dialog).click();
    await expect(dialog).toBeHidden();
    await expect(feedback).toContainText('Chapter “Lost Answer Chapter” was already created.');
    const lost = chaptersTitled(db, 'Lost Answer Chapter');
    expect(lost).toHaveLength(1);
    expect(contentsFor(db, lost[0].id)).toBe(1);
    expect(new Set(posts.slice(1).map((post) => post.key)).size).toBe(1);
    expect(posts[1].key).not.toBe(posts[0].key);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});

test('standalone New Chapter: a refusal stays in place; keyed creation opens the Chapter; a lost answer is recovered once', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, app, db, control }) => {
    const book = app.locals.bookService.createBook({ title: 'Standalone Book' });
    const direct = `${origin}/notes/books/${book.id}/chapters/new`;
    await page.goto(direct);
    await waitForDiscovery(page, book.id);
    const posts = trackChapterPosts(page);
    const dialog = page.locator('#chapter-create-dialog[open]');

    // A refusal (blank title) is shown on the field without leaving the page.
    await dialog.locator('[name="title"]').fill('   ');
    await createButton(dialog).click();
    await expect(dialog.locator('[name="title"]')).toHaveAttribute('aria-invalid', 'true');
    await expect(dialog.locator('[data-dialog-field="title"] .field-error-message')).toHaveText('Title is required.');
    await expect(page).toHaveURL(direct);
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected']);

    await dialog.locator('[name="title"]').fill('Standalone Chapter');
    await createButton(dialog).click();
    await expect(page).toHaveURL(/\/notes\/chapters\/\d+$/);
    const [created] = chaptersTitled(db, 'Standalone Chapter');
    expect(page.url()).toMatch(new RegExp(`/notes/chapters/${created.id}$`));
    await expect(page.locator('h1.app-section-title')).toHaveText('Notes — Standalone Chapter');
    expect(identityOf(db, created.id)).toBe(receipts(db)[1].operation_id);
    expect(posts.map((post) => post.key)).toEqual([expect.stringMatching(/^cco1\./), expect.stringMatching(/^cco1\./)]);

    // Lost answer on the standalone form: the recovery panel, then the
    // identical retry opens the one Chapter.
    await page.goto(direct);
    await waitForDiscovery(page, book.id);
    control.drop = true;
    const reopened = page.locator('#chapter-create-dialog[open]');
    await reopened.locator('[name="title"]').fill('Standalone Lost Chapter');
    await createButton(reopened).click();
    await expect(reopened.locator('[data-creation-recovery]')).toBeVisible();
    expect(chaptersTitled(db, 'Standalone Lost Chapter')).toHaveLength(1);
    control.drop = false;
    await createButton(reopened).click();
    await expect(page).toHaveURL(/\/notes\/chapters\/\d+$/);
    const lost = chaptersTitled(db, 'Standalone Lost Chapter');
    expect(lost).toHaveLength(1);
    expect(page.url()).toMatch(new RegExp(`/notes/chapters/${lost[0].id}$`));
    expect(contentsFor(db, lost[0].id)).toBe(1);
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected', 'committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});

// Chapter creation requires a key, which only the controller sends. Without
// fetch, Create sends nothing (no unkeyed submission the server would answer
// 428) and keeps the draft, on Book Detail and on the standalone form.
test('without fetch, New Chapter sends nothing and keeps the draft', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.addInitScript(() => { window.fetch = undefined; });
  await withApp(async ({ origin, app, db }) => {
    const book = app.locals.bookService.createBook({ title: 'No Fetch Book' });
    const posts = trackChapterPosts(page);
    const dialog = page.locator('#chapter-create-dialog');
    const refusal = 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.';

    await page.goto(`${origin}/notes/books/${book.id}`);
    await page.waitForFunction(() => document.getElementById('chapter-create-dialog')
      ?.__creatorCrateAppDialogState?.chapterDialogBound === true);
    await page.locator('.page-heading [data-dialog-open="chapter-create-dialog"]').click();
    await dialog.locator('[name="title"]').fill('No Fetch Chapter');
    await createButton(dialog).click();
    await expect(dialog.locator('[data-dialog-error-text]')).toHaveText(refusal);
    await expect(dialog).toBeVisible();
    await expect(dialog.locator('[name="title"]')).toHaveValue('No Fetch Chapter');

    await page.goto(`${origin}/notes/books/${book.id}/chapters/new`);
    await page.waitForFunction(() => document.getElementById('chapter-create-dialog')
      ?.__creatorCrateAppDialogState?.chapterDialogBound === true);
    await dialog.locator('[name="title"]').fill('No Fetch Standalone Chapter');
    await createButton(dialog).click();
    await expect(dialog.locator('[data-dialog-error-text]')).toHaveText(refusal);
    expect(new URL(page.url()).pathname).toBe(`/notes/books/${book.id}/chapters/new`);

    expect(posts).toEqual([]);
    expect(chaptersTitled(db, 'No Fetch Chapter')).toEqual([]);
    expect(chaptersTitled(db, 'No Fetch Standalone Chapter')).toEqual([]);
  });
  expect(pageErrors).toEqual([]);
});
