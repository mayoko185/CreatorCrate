import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import sharp from 'sharp';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';

// ID-07.1a — coverless Book creation through the shared creation controller on
// the two maintained surfaces: the Notes shelf New Book dialog and the
// standalone New Book form (/notes/books/new). Each keyed submission creates
// at most one Book, a lost answer keeps the operation and the draft, and a
// Create with a cover image keeps the existing unkeyed upload.

const SESSION_KEY = 'notes:books:create';

// While `control.drop` is set, every POST /notes/books answer is dropped after
// the route ran (the Book committed, the browser never hears about it). It
// stays set until cleared, because Chromium itself resends a POST once when
// its reused connection is reset (same Idempotency-Key, so a replay).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.drop && req.method === 'POST' && req.path === '/notes/books') {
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id071a-browser-'));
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
    await run({ origin: `http://127.0.0.1:${server.address().port}`, db, root, control });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const booksTitled = (db, title) => db.prepare('SELECT * FROM books WHERE title = ?').all(title);
const receipts = (db) => db.prepare(`SELECT operation_id, state, target_scope FROM creation_operations
  WHERE operation_type = 'notes.book.create' ORDER BY issued_at, operation_id`).all();
const identityOf = (db, bookId) => db.prepare('SELECT operation_id FROM book_creation_operations WHERE book_id = ?').pluck().get(bookId);
const createButton = (dialog) => dialog.getByRole('button', { name: 'Create', exact: true });

function trackBookPosts(page) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/notes/books') {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

async function waitForDiscovery(page) {
  await page.waitForFunction((key) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(key)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, SESSION_KEY);
}

async function coverFile(root) {
  const file = path.join(root, 'cover.png');
  fs.writeFileSync(file, await sharp({ create: { width: 20, height: 10, channels: 3, background: 'blue' } }).png().toBuffer());
  return file;
}

test('shelf New Book: keyed coverless creation, then a lost answer resolved by Create without a second Book', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, control }) => {
    await page.goto(`${origin}/notes`);
    await page.waitForFunction(() => {
      const state = document.getElementById('book-create-dialog')?.__creatorCrateAppDialogState;
      return state?.bookCreateBound === true && Boolean(state.creation);
    });
    await waitForDiscovery(page);
    const posts = trackBookPosts(page);
    const dialog = page.locator('#book-create-dialog');
    const trigger = page.locator('.page-heading [data-dialog-open="book-create-dialog"]');

    await trigger.click();
    await dialog.locator('#title').fill('Keyed Shelf Book');
    await createButton(dialog).click();
    await expect(dialog).toBeHidden();
    const feedback = page.locator('[data-dialog-feedback]');
    await expect(feedback).toContainText('Book “Keyed Shelf Book” created.');
    const [created] = booksTitled(db, 'Keyed Shelf Book');
    await expect(feedback.getByRole('link', { name: 'View Book' })).toHaveAttribute('href', `/notes/books/${created.id}`);
    await expect(page.locator('.notes-book-card-title a', { hasText: 'Keyed Shelf Book' })).toBeVisible();
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed', target_scope: 'books' })]);
    expect(identityOf(db, created.id)).toBe(receipts(db)[0].operation_id);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);

    // Lost answer: the Book commits, the browser hears nothing.
    control.drop = true;
    await trigger.click();
    await dialog.locator('#title').fill('Lost Answer Book');
    await createButton(dialog).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    expect(booksTitled(db, 'Lost Answer Book')).toHaveLength(1);
    // The legacy unconfirmed wording is not shown beside the recovery panel.
    await expect(dialog.locator('[data-dialog-error-text]')).not.toContainText('Could not confirm whether the Book was created');
    await expect(dialog.locator('#title')).toHaveValue('Lost Answer Book');
    // Create again resends the identical original under its key; nothing new.
    control.drop = false;
    await createButton(dialog).click();
    await expect(dialog).toBeHidden();
    await expect(feedback).toContainText('Book “Lost Answer Book” was already created.');
    expect(booksTitled(db, 'Lost Answer Book')).toHaveLength(1);
    expect(new Set(posts.slice(1).map((post) => post.key)).size).toBe(1);
    expect(posts[1].key).not.toBe(posts[0].key);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});

test('shelf New Book: a cover upload keeps the existing unkeyed submission', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, root }) => {
    await page.goto(`${origin}/notes`);
    await waitForDiscovery(page);
    const posts = trackBookPosts(page);
    const dialog = page.locator('#book-create-dialog');
    await page.locator('.page-heading [data-dialog-open="book-create-dialog"]').click();
    await dialog.locator('#title').fill('Covered Book');
    await dialog.locator('summary', { hasText: 'Book cover' }).click();
    await dialog.locator('#book-cover').setInputFiles(await coverFile(root));
    await createButton(dialog).click();
    await expect(dialog).toBeHidden();
    await expect(page.locator('[data-dialog-feedback]')).toContainText('Book “Covered Book” created.');
    const [created] = booksTitled(db, 'Covered Book');
    expect(created).toBeTruthy();
    expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(1);
    expect(identityOf(db, created.id)).toBeUndefined();
    expect(receipts(db)).toEqual([]);
    expect(posts).toEqual([{ key: null }]);
  });
  expect(pageErrors).toEqual([]);
});

test('standalone New Book: keyed creation opens the Book; a refusal stays in place; a lost answer is recovered once', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, control }) => {
    await page.goto(`${origin}/notes/books/new`);
    await waitForDiscovery(page);
    const posts = trackBookPosts(page);
    const dialog = page.locator('#book-create-dialog[open]');

    // A refusal (blank title) is shown on the field without leaving the page.
    await dialog.locator('#title').fill('   ');
    await createButton(dialog).click();
    await expect(dialog.locator('#title')).toHaveAttribute('aria-invalid', 'true');
    await expect(dialog.locator('[data-dialog-field="title"] .field-error-message')).toHaveText('Title is required.');
    await expect(page).toHaveURL(/\/notes\/books\/new$/);
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected']);

    await dialog.locator('#title').fill('Standalone Keyed Book');
    await createButton(dialog).click();
    await expect(page).toHaveURL(/\/notes\/books\/\d+$/);
    const [created] = booksTitled(db, 'Standalone Keyed Book');
    expect(page.url()).toMatch(new RegExp(`/notes/books/${created.id}$`));
    expect(identityOf(db, created.id)).toBe(receipts(db)[1].operation_id);
    expect(posts.map((post) => post.key)).toEqual([expect.stringMatching(/^cco1\./), expect.stringMatching(/^cco1\./)]);

    // Lost answer on the standalone form: the recovery panel, then the
    // identical retry opens the one Book.
    await page.goto(`${origin}/notes/books/new`);
    await waitForDiscovery(page);
    control.drop = true;
    const reopened = page.locator('#book-create-dialog[open]');
    await reopened.locator('#title').fill('Standalone Lost Book');
    await createButton(reopened).click();
    await expect(reopened.locator('[data-creation-recovery]')).toBeVisible();
    expect(booksTitled(db, 'Standalone Lost Book')).toHaveLength(1);
    control.drop = false;
    await createButton(reopened).click();
    await expect(page).toHaveURL(/\/notes\/books\/\d+$/);
    const [lost] = booksTitled(db, 'Standalone Lost Book');
    expect(page.url()).toMatch(new RegExp(`/notes/books/${lost.id}$`));
    expect(booksTitled(db, 'Standalone Lost Book')).toHaveLength(1);
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected', 'committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});

test('standalone New Book: a cover upload stays native and unkeyed', async ({ page }) => {
  await withApp(async ({ origin, db, root }) => {
    await page.goto(`${origin}/notes/books/new`);
    await waitForDiscovery(page);
    const posts = trackBookPosts(page);
    const dialog = page.locator('#book-create-dialog[open]');
    await dialog.locator('#title').fill('Standalone Covered');
    await dialog.locator('summary', { hasText: 'Book cover' }).click();
    await dialog.locator('#book-cover').setInputFiles(await coverFile(root));
    await createButton(dialog).click();
    await expect(page).toHaveURL(/\/notes\/books\/\d+$/);
    const [created] = booksTitled(db, 'Standalone Covered');
    expect(identityOf(db, created.id)).toBeUndefined();
    expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(1);
    expect(receipts(db)).toEqual([]);
    expect(posts).toEqual([{ key: null }]);
  });
});

// A coverless Create requires a key, which only the controller sends. Without
// fetch it sends nothing and keeps the draft (no unkeyed submission the server
// would answer 428), on the shelf and on the standalone form; a cover upload
// is still the native unkeyed submission.
test('without fetch, a coverless New Book sends nothing; a cover upload is still sent', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.addInitScript(() => { window.fetch = undefined; });
  await withApp(async ({ origin, db, root }) => {
    const posts = trackBookPosts(page);
    const refusal = 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.';

    await page.goto(`${origin}/notes`);
    await page.waitForFunction(() => Boolean(document.getElementById('book-create-dialog')?.__creatorCrateAppDialogState));
    await page.locator('.page-heading [data-dialog-open="book-create-dialog"]').click();
    const shelf = page.locator('#book-create-dialog');
    await shelf.locator('#title').fill('No Fetch Shelf');
    await createButton(shelf).click();
    await expect(shelf.locator('[data-dialog-error-text]')).toHaveText(refusal);
    await expect(shelf.locator('#title')).toHaveValue('No Fetch Shelf');

    await page.goto(`${origin}/notes/books/new`);
    const standalone = page.locator('#book-create-dialog[open]');
    await standalone.locator('#title').fill('No Fetch Standalone');
    await createButton(standalone).click();
    await expect(standalone.locator('[data-dialog-error-text]')).toHaveText(refusal);
    expect(new URL(page.url()).pathname).toBe('/notes/books/new');
    expect(posts).toEqual([]);

    await standalone.locator('summary', { hasText: 'Book cover' }).click();
    await standalone.locator('#book-cover').setInputFiles(await coverFile(root));
    await createButton(standalone).click();
    await expect(page).toHaveURL(/\/notes\/books\/\d+$/);
    expect(posts).toEqual([{ key: null }]);
    expect(booksTitled(db, 'No Fetch Shelf')).toEqual([]);
    expect(booksTitled(db, 'No Fetch Standalone')).toHaveLength(1);
    expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(1);
    expect(receipts(db)).toEqual([]);
  });
  expect(pageErrors).toEqual([]);
});
