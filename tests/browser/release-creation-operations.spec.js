import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';

// ID-06.1 — standard Release creation through the shared creation controller
// on the three maintained surfaces: the Dashboard and Releases New Release
// dialogs and the standalone New Release form reached from Project Detail.
// Each keyed submission creates at most one Release, a lost answer keeps the
// operation and the draft, and a reopened form recovers the earlier
// submission instead of starting a second creation.

const SESSION_KEY = 'releases:create';

// While `control.drop` is set, every POST /releases answer is dropped after the
// route ran (the Release committed, the browser never hears about it). It
// stays set until cleared, because Chromium itself resends a POST once when its
// reused connection is reset (same Idempotency-Key, so a replay).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.drop && req.method === 'POST' && req.path === '/releases') {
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id061-browser-'));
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
    app.locals.socialPrepSettingsService.setPlatforms(['x', 'bluesky']);
    const project = app.locals.projectService.create({ title: 'Keyed Release Project' });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    await run({ origin: `http://127.0.0.1:${server.address().port}`, app, db, project, control });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const releasesTitled = (db, title) => db.prepare('SELECT * FROM releases WHERE title = ?').all(title);
const receipts = (db) => db.prepare(`SELECT operation_id, state, operation_type, target_scope FROM creation_operations
  WHERE operation_type = 'releases.release.create' ORDER BY issued_at, operation_id`).all();
const identityOf = (db, releaseId) => db.prepare('SELECT operation_id FROM release_creation_operations WHERE release_id = ?').pluck().get(releaseId);

function trackReleasePosts(page) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/releases') {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

// The session's discovery of earlier submissions has finished.
async function waitForDiscovery(page) {
  await page.waitForFunction((key) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(key)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, SESSION_KEY);
}

async function waitForDialog(page) {
  await page.waitForFunction(() => {
    const state = document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState;
    return state?.releaseCreateBound === true && Boolean(state.creation);
  });
  await waitForDiscovery(page);
}

async function chooseProject(form, projectId) {
  const dropdown = form.locator('#release-create-project');
  if (!await dropdown.evaluate((element) => element.open)) await dropdown.locator('summary').click();
  await form.locator(`input[name="projectId"][value="${projectId}"]`).click({ force: true });
}

test('Dashboard New Release: keyed creation, then a lost answer resolved by Check result without a second Release', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project, control }) => {
    await page.goto(`${origin}/`);
    await waitForDialog(page);
    const posts = trackReleasePosts(page);
    const dialog = page.locator('#release-create-dialog');
    const form = page.locator('#release-create-form');
    const trigger = page.locator('[data-dialog-open="release-create-dialog"]').first();

    await trigger.click();
    await chooseProject(form, project.id);
    await form.getByLabel('Title').fill('Dashboard Keyed Release');
    await form.getByLabel('No set release date').check();
    await dialog.getByRole('button', { name: 'Create release' }).click();
    await expect(dialog).toBeHidden();
    const feedback = page.locator('[data-dialog-feedback]');
    await expect(feedback).toContainText('Release “Dashboard Keyed Release” created.');
    const [created] = releasesTitled(db, 'Dashboard Keyed Release');
    expect(created).toMatchObject({ project_id: project.id, planned_date: null, planned_time: null });
    await expect(feedback.getByRole('link', { name: 'View Release' })).toHaveAttribute('href', `/releases/${created.id}`);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed', target_scope: 'releases' })]);
    expect(identityOf(db, created.id)).toBe(receipts(db)[0].operation_id);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);

    // Lost answer: the Release commits, the browser hears nothing.
    control.drop = true;
    await trigger.click();
    await chooseProject(form, project.id);
    await form.getByLabel('Title').fill('Dashboard Lost Answer');
    await form.getByLabel('No set release date').check();
    await dialog.getByRole('button', { name: 'Create release' }).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    expect(releasesTitled(db, 'Dashboard Lost Answer')).toHaveLength(1);
    // Create again resends the identical original under its key; nothing new.
    control.drop = false;
    await dialog.getByRole('button', { name: 'Create release' }).click();
    await expect(dialog).toBeHidden();
    await expect(feedback).toContainText('Release “Dashboard Lost Answer” was already created.');
    expect(releasesTitled(db, 'Dashboard Lost Answer')).toHaveLength(1);
    // Every later request (the browser's own resend included) carried the one original key.
    expect(new Set(posts.slice(1).map((post) => post.key)).size).toBe(1);
    expect(posts[1].key).not.toBe(posts[0].key);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});

test('Releases New Release: an uncommitted original survives closing and reloading, and is completed once by verified re-entry', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project }) => {
    await page.goto(`${origin}/releases`);
    await waitForDialog(page);
    const posts = trackReleasePosts(page);
    const dialog = page.locator('#release-create-dialog');
    const form = page.locator('#release-create-form');
    const trigger = page.locator('.page-heading [data-dialog-open="release-create-dialog"]');

    // The first attempt is admitted but rolls back (the operation stays accepted).
    db.exec("CREATE TEMP TRIGGER id061_fail BEFORE INSERT ON releases BEGIN SELECT RAISE(ABORT, 'ID-06.1 injected'); END");
    const fill = async () => {
      await chooseProject(form, project.id);
      await form.getByLabel('Title').fill('Releases Reopened Release');
      await form.getByLabel('Notes').fill('Exact notes');
      await form.getByLabel('No set release date').check();
    };
    await trigger.click();
    await fill();
    await dialog.getByRole('button', { name: 'Create release' }).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toContainText('The original submission did not complete. Retrying it is safe.');
    expect(receipts(db).map((row) => row.state)).toEqual(['accepted']);
    expect(releasesTitled(db, 'Releases Reopened Release')).toHaveLength(0);

    // Closing keeps the draft; the operation is announced on the page.
    await dialog.getByRole('button', { name: 'Close New Release', exact: true }).click();
    await expect(dialog).toBeHidden();
    await expect(page.locator('[data-creation-hint="release-create-dialog"]')).toBeVisible();

    // Reopen after a reload: the earlier admitted operation is recovered, and
    // a new creation is not started beside it.
    await page.reload();
    await waitForDialog(page);
    await trigger.click();
    await expect(panel).toContainText('The original submission may still complete.');
    await expect(panel.locator('[data-creation-action="retry-current"]')).toBeVisible();
    db.exec('DROP TRIGGER temp.id061_fail');
    await fill();
    await panel.locator('[data-creation-action="retry-current"]').click();
    await expect(dialog).toBeHidden();
    const created = releasesTitled(db, 'Releases Reopened Release');
    expect(created).toHaveLength(1);
    expect(created[0]).toMatchObject({ notes: 'Exact notes', planned_date: null });
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(identityOf(db, created[0].id)).toBe(receipts(db)[0].operation_id);
    expect(posts.map((post) => post.key.slice(0, 5))).toEqual(['cco1.', 'ccr1.']);
    await expect(page.locator('[data-releases-live-region]')).toContainText('Releases Reopened Release');
  });
  expect(pageErrors).toEqual([]);
});

test('Project Detail standalone New Release: keyed creation opens the Release; refusals stay in place; a reopened form recovers a lost answer', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project, control }) => {
    const openStandalone = async () => {
      await page.goto(`${origin}/projects/${project.id}`);
      await page.getByRole('link', { name: 'Create release record' }).click();
      await expect(page).toHaveURL(`${origin}/releases/new?projectId=${project.id}`);
      await page.waitForFunction(() => document.getElementById('release-form')?.__creatorCrateReleaseCreateStandalone === true);
      await waitForDiscovery(page);
    };
    const posts = trackReleasePosts(page);
    const form = page.locator('#release-form');
    const create = page.locator('.page-heading button[type="submit"][form="release-form"]');

    // A refusal is shown in place; nothing navigates and nothing is created.
    await openStandalone();
    await form.getByLabel('Title').fill('   ');
    await create.click();
    await expect(form.locator('[data-dialog-field="title"] .field-error-message')).toHaveText('Title is required.');
    await expect(form.getByLabel('Title')).toHaveAttribute('aria-invalid', 'true');
    expect(new URL(page.url()).pathname).toBe('/releases/new');
    expect(db.prepare('SELECT COUNT(*) FROM releases').pluck().get()).toBe(0);
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected']);

    // The corrected draft is a new operation; success opens the Release.
    await form.getByLabel('Title').fill('Standalone Keyed Release');
    await form.getByLabel('Scheduled date', { exact: true }).fill('2031-04-06');
    await form.getByLabel('Scheduled time', { exact: true }).fill('09:30');
    await create.click();
    await page.waitForURL(/\/releases\/\d+$/);
    const [created] = releasesTitled(db, 'Standalone Keyed Release');
    expect(created).toMatchObject({ project_id: project.id, planned_date: '2031-04-06', planned_time: '09:30' });
    expect(new URL(page.url()).pathname).toBe(`/releases/${created.id}`);
    expect(identityOf(db, created.id)).toBeTruthy();

    // Lost answer, then the form is closed (navigated away) and reopened.
    control.drop = true;
    await openStandalone();
    await form.getByLabel('Title').fill('Standalone Lost Answer');
    await form.getByLabel('No set release date').check();
    await create.click();
    const panel = page.locator('[data-release-create-recovery]');
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    expect(releasesTitled(db, 'Standalone Lost Answer')).toHaveLength(1);
    expect(new URL(page.url()).pathname).toBe('/releases/new');
    control.drop = false;
    await openStandalone();
    const [lost] = releasesTitled(db, 'Standalone Lost Answer');
    await expect(panel).toContainText('The original submission was created.');
    await expect(panel.getByRole('link', { name: 'View result' })).toHaveAttribute('href', `/releases/${lost.id}`);
    expect(releasesTitled(db, 'Standalone Lost Answer')).toHaveLength(1);
    // One key per operation: refused, created, and the lost-answer original.
    expect(new Set(posts.map((post) => post.key)).size).toBe(3);
    expect(posts.every((post) => /^cco1\./.test(post.key))).toBe(true);
  });
  expect(pageErrors).toEqual([]);
});

// ID-06-F1 (F3) — a platform removed from configuration after it was chosen:
// the standalone form shows the refusal on Platforms, accessibly.
test('Project Detail standalone New Release: a removed platform is refused on the Platforms field', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, app, db, project }) => {
    await page.goto(`${origin}/releases/new?projectId=${project.id}`);
    await page.waitForFunction(() => document.getElementById('release-form')?.__creatorCrateReleaseCreateStandalone === true);
    await waitForDiscovery(page);
    const form = page.locator('#release-form');
    const create = page.locator('.page-heading button[type="submit"][form="release-form"]');
    await form.getByLabel('Title').fill('Removed Platform Release');
    const platforms = form.locator('#release-platforms');
    if (!await platforms.evaluate((element) => element.open)) await platforms.locator('summary').click();
    await form.locator('input[name="selectedPlatforms"][value="x"]').check();
    app.locals.socialPrepSettingsService.setPlatforms(['bluesky']);
    const answer = page.waitForResponse((response) => response.request().method() === 'POST'
      && new URL(response.url()).pathname === '/releases');
    await create.click();
    expect((await answer).status()).toBe(422);

    const field = form.locator('[data-dialog-field="selectedPlatforms"]');
    const message = field.locator('.field-error-message');
    await expect(message).toHaveText('Select valid configured platforms.');
    await expect(message).toBeVisible();
    await expect(field).toHaveClass(/field-error/);
    const messageId = await message.getAttribute('id');
    const summary = field.locator('summary');
    await expect(summary).toHaveAttribute('aria-invalid', 'true');
    expect((await summary.getAttribute('aria-describedby')).split(/\s+/)).toContain(messageId);
    await expect(form.locator('input[name="selectedPlatforms"][value="x"]')).toHaveAttribute('aria-invalid', 'true');
    expect(new URL(page.url()).pathname).toBe('/releases/new');
    expect(releasesTitled(db, 'Removed Platform Release')).toHaveLength(0);

    // A corrected submission clears the field error and creates the Release.
    if (!await platforms.evaluate((element) => element.open)) await platforms.locator('summary').click();
    await form.locator('input[name="selectedPlatforms"][value="x"]').uncheck();
    await create.click();
    await page.waitForURL(/\/releases\/\d+$/);
    expect(releasesTitled(db, 'Removed Platform Release')).toHaveLength(1);
  });
  expect(pageErrors).toEqual([]);
});

// Release creation requires a key, which only the controller sends. Without
// fetch, Create on the Dashboard dialog and on the standalone form sends
// nothing (no unkeyed submission the server would answer 428) and keeps the
// draft.
test('without fetch, New Release sends nothing and keeps the draft (Dashboard dialog and standalone form)', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.addInitScript(() => { window.fetch = undefined; });
  await withApp(async ({ origin, db, project }) => {
    const posts = trackReleasePosts(page);

    await page.goto(`${origin}/`);
    await page.waitForFunction(() => document.getElementById('release-create-dialog')
      ?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    const dialog = page.locator('#release-create-dialog');
    const form = page.locator('#release-create-form');
    await page.locator('[data-dialog-open="release-create-dialog"]').first().click();
    await chooseProject(form, project.id);
    await form.getByLabel('Title').fill('No Fetch Dialog Release');
    await form.getByLabel('No set release date').check();
    await dialog.getByRole('button', { name: 'Create release' }).click();
    await expect(dialog.locator('[data-dialog-error-text]')).toHaveText('This browser cannot send the submission from here. Nothing was sent; your draft is still here.');
    await expect(dialog).toBeVisible();
    await expect(form.getByLabel('Title')).toHaveValue('No Fetch Dialog Release');
    expect(new URL(page.url()).pathname).toBe('/');

    await page.goto(`${origin}/releases/new?projectId=${project.id}`);
    await page.waitForFunction(() => document.getElementById('release-form')?.__creatorCrateReleaseCreateNative === true);
    const standalone = page.locator('#release-form');
    await standalone.getByLabel('Title').fill('No Fetch Standalone Release');
    await page.locator('.page-heading button[type="submit"][form="release-form"]').click();
    await expect(page.locator('[data-release-create-error-summary]')).toContainText('This browser cannot send the submission from here. Nothing was sent; your draft is still here.');
    await expect(standalone.getByLabel('Title')).toHaveValue('No Fetch Standalone Release');
    expect(new URL(page.url()).pathname).toBe('/releases/new');

    expect(posts).toEqual([]);
    expect(db.prepare('SELECT COUNT(*) FROM releases').pluck().get()).toBe(0);
  });
  expect(pageErrors).toEqual([]);
});
