import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import sharp from 'sharp';
import { createApp } from '../helpers/app.js';
import { closeDatabase } from '../../src/db.js';
import { installationAuthentication } from '../helpers/native-authentication-double.js';
import { openTestDatabase } from '../helpers/database.js';
import { releaseRecords } from '../helpers/release-records.js';

// ID-06.2 — Release creation from selected Project Assets through the shared
// creation controller: the in-place Project Assets dialog and the Releases
// handoff dialog the 307 preparation opens. Each keyed submission creates at
// most one Release with its ordered attachments; the preparation writes
// nothing; a lost answer keeps the operation and the draft; success navigates
// (handoff) or links (Project Assets) to Manage Release Assets as before.

const TYPE = 'releases.selected-assets-release.create';
const FILES = ['a.png', 'b.png', 'c.png'];

// While `control.drop` is set, every POST /releases answer is dropped after the
// route ran. It stays set until cleared: Chromium resends a POST once when its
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id062-browser-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot); fs.mkdirSync(appDataRoot);
  const db = openTestDatabase(path.join(root, 'test.db'));
  const control = { drop: false };
  let server;
  try {
    const authentication = installationAuthentication(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot, authentication, creationOperationIntegrationRouter: responseDropper(control),
    });
    releaseRecords(db).savePreparation({ platforms: ['x', 'bluesky'] });
    const project = app.locals.projectService.create({ title: 'Keyed Selection Project', status: 'tbd' });
    const categories = app.locals.projectAssetCategoryService;
    if (!categories.listForReorder(project.id).some((candidate) => candidate.directory_slug === 'wip')) {
      categories.addWithDirectory(project.id, { displayName: 'WIP', directorySlug: 'wip' });
    }
    const category = categories.listForReorder(project.id).find((candidate) => candidate.directory_slug === 'wip');
    const categoryDir = path.join(projectsRoot, project.project_dir, 'wip');
    fs.mkdirSync(categoryDir, { recursive: true });
    for (const filename of FILES) {
      await sharp({ create: { width: 12, height: 12, channels: 3, background: { r: 30, g: 120, b: 60 } } })
        .png().toFile(path.join(categoryDir, filename));
    }
    app.locals.assetScanner.scanProjectAssets(project.id);
    const ids = Object.fromEntries(db.prepare('SELECT id, filename FROM assets WHERE project_id = ?')
      .all(project.id).map((asset) => [asset.filename, asset.id]));
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const origin = `http://127.0.0.1:${server.address().port}`;
    await run({ origin, db, project, ids, control, assetsUrl: `${origin}/projects/${project.id}/assets?category=${category.id}` });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const receipts = (db) => db.prepare(`SELECT operation_id, state, target_scope FROM creation_operations
  WHERE operation_type = ? ORDER BY issued_at, operation_id`).all(TYPE);
const releasesTitled = (db, title) => db.prepare('SELECT * FROM releases WHERE title = ?').all(title);
const attachments = (db, releaseId) => db.prepare('SELECT asset_id FROM release_assets WHERE release_id = ? ORDER BY sort_order')
  .pluck().all(releaseId);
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

const sessionKey = (project) => `releases:selected-assets:project:${project.id}`;
async function waitForDiscovery(page, key) {
  await page.waitForFunction((sessionName) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(sessionName)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, key);
}

const checkbox = (page, id) => page.locator(`input[name="selectedAssetIds"][form="bulk-select-form"][value="${id}"]`);
const trigger = (page) => page.locator('[data-asset-actions-panel] [data-dialog-open="release-create-dialog"]');

test('Project Assets dialog: keyed project-scoped creation with ordered attachments and Manage Release Assets', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl }) => {
    await page.goto(assetsUrl);
    await page.waitForFunction(() => {
      const state = document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState;
      return state?.releaseCreateBound === true && Boolean(state.creation);
    });
    await waitForDiscovery(page, sessionKey(project));
    expect(receipts(db)).toEqual([]);
    const posts = trackReleasePosts(page);
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');

    for (const name of ['c.png', 'a.png']) await checkbox(page, ids[name]).check({ force: true });
    await trigger(page).click();
    await form.getByLabel('Title').fill('Keyed In Place');
    await dialog.locator('[data-dialog-submit]').click();
    const feedback = page.locator('[data-dialog-feedback]');
    await expect(feedback).toContainText('Release “Keyed In Place” created with 2 assets.');
    const [created] = releasesTitled(db, 'Keyed In Place');
    await expect(feedback.locator('[data-release-create-manage-assets]')).toHaveAttribute('href', `/releases/${created.id}/assets`);
    // Document order of the selection form, exactly as before.
    expect(attachments(db, created.id)).toEqual([ids['a.png'], ids['c.png']]);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed', target_scope: `project:${project.id}` })]);
    expect(identityOf(db, created.id)).toBe(receipts(db)[0].operation_id);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);
    expect(pageErrors).toEqual([]);
  });
});

// The 307 preparation is the selection form's native New release submission
// (POST /projects/:id/assets/create-release); the enhanced page opens the
// in-place dialog instead, so the same native request is sent here.
async function openHandoff(page, project, ids, names) {
  const selected = names.map((name) => String(ids[name]));
  await Promise.all([
    page.waitForURL(/\/releases\?new=assets&projectId=\d+$/),
    page.evaluate(({ projectId, assetIds }) => {
      const form = document.createElement('form');
      form.method = 'post';
      form.action = `/projects/${projectId}/assets/create-release`;
      const add = (name, value) => {
        const input = document.createElement('input');
        input.type = 'hidden';
        input.name = name;
        input.value = value;
        form.append(input);
      };
      add('_csrf', document.querySelector('input[name="_csrf"]').value);
      add('returnTo', `/projects/${projectId}/assets`);
      assetIds.forEach((id) => add('selectedAssetIds', id));
      document.body.append(form);
      form.submit();
    }, { projectId: project.id, assetIds: selected }),
  ]);
  await page.waitForFunction(() => document.getElementById('release-create-form')?.__creatorCrateReleaseCreateNative === true);
}

test('Releases handoff: the preparation writes nothing; a keyed Create navigates to Manage Release Assets', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl }) => {
    await page.goto(assetsUrl);
    await page.waitForFunction(() => document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    await openHandoff(page, project, ids, ['b.png', 'a.png']);
    await waitForDiscovery(page, sessionKey(project));
    expect(db.prepare('SELECT COUNT(*) AS n FROM releases').get().n).toBe(0);
    expect(receipts(db)).toEqual([]);
    const posts = trackReleasePosts(page);
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');
    await expect(dialog).toBeVisible();
    await expect(form.locator('input[name="title"]')).toHaveValue('Keyed Selection Project');
    await form.locator('input[name="title"]').fill('Keyed Handoff');
    await Promise.all([
      page.waitForURL(/\/releases\/\d+\/assets$/),
      dialog.getByRole('button', { name: 'Create release' }).click(),
    ]);
    const [created] = releasesTitled(db, 'Keyed Handoff');
    expect(new URL(page.url()).pathname).toBe(`/releases/${created.id}/assets`);
    // The prepared selection's order, first occurrence first.
    expect(attachments(db, created.id)).toEqual([ids['b.png'], ids['a.png']]);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed', target_scope: `project:${project.id}` })]);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);
    expect(pageErrors).toEqual([]);
  });
});

test('Releases handoff: a lost answer keeps the draft and operation; Check result opens the one Release', async ({ page }) => {
  await withApp(async ({ db, project, ids, assetsUrl, control }) => {
    await page.goto(assetsUrl);
    await page.waitForFunction(() => document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    await openHandoff(page, project, ids, ['c.png', 'b.png']);
    await waitForDiscovery(page, sessionKey(project));
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');
    await form.locator('input[name="title"]').fill('Handoff Lost Answer');

    control.drop = true;
    await dialog.getByRole('button', { name: 'Create release' }).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed. Your draft is still here.");
    await expect(dialog).toBeVisible();
    await expect(form.locator('input[name="title"]')).toHaveValue('Handoff Lost Answer');
    expect(new URL(page.url()).pathname).toBe('/releases');
    expect(releasesTitled(db, 'Handoff Lost Answer')).toHaveLength(1);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    control.drop = false;

    await Promise.all([
      page.waitForURL(/\/releases\/\d+\/assets$/),
      panel.locator('[data-creation-action="check"]').click(),
    ]);
    const [created] = releasesTitled(db, 'Handoff Lost Answer');
    expect(new URL(page.url()).pathname).toBe(`/releases/${created.id}/assets`);
    expect(attachments(db, created.id)).toEqual([ids['c.png'], ids['b.png']]);
    expect(receipts(db)).toHaveLength(1);
  });
});

// ID-06-F1 (F1) — an accepted operation recovered after a reload has no
// retained selection; the reopened dialog takes the page's current selection,
// so Verify re-entered values sends the original attachment ids.
test('Project Assets dialog: after a reload, Verify re-entered values sends the re-selected assets', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl }) => {
    const ready = async () => {
      await page.waitForFunction(() => {
        const state = document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState;
        return state?.releaseCreateBound === true && Boolean(state.creation);
      });
      await waitForDiscovery(page, sessionKey(project));
    };
    const bodies = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && new URL(request.url()).pathname === '/releases') {
        bodies.push({ key: request.headers()['idempotency-key'] ?? null, body: request.postData() || '' });
      }
    });
    await page.goto(assetsUrl);
    await ready();
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');
    const panel = dialog.locator('[data-creation-recovery]');
    const selectAndOpen = async () => {
      for (const name of ['c.png', 'a.png']) await checkbox(page, ids[name]).check({ force: true });
      await trigger(page).click();
      await expect(dialog).toBeVisible();
    };

    // The original is admitted but rolls back: the operation stays accepted.
    db.exec("CREATE TEMP TRIGGER id06f1_fail BEFORE INSERT ON releases BEGIN SELECT RAISE(ABORT, 'ID-06-F1 injected'); END");
    await selectAndOpen();
    await form.getByLabel('Title').fill('Recovered Selection');
    await dialog.locator('[data-dialog-submit]').click();
    await expect(panel).toContainText('The original submission did not complete. Retrying it is safe.');
    expect(receipts(db).map((row) => row.state)).toEqual(['accepted']);

    await page.reload();
    await ready();
    db.exec('DROP TRIGGER temp.id06f1_fail');
    await selectAndOpen();
    await expect(panel).toContainText('The original submission may still complete.');
    await expect(form.locator('input[type="hidden"][name="selectedAssetIds"]')).toHaveCount(2);
    await expect(form.locator('[data-release-create-selection-summary]')).toHaveText('Creating a release from 2 selected assets.');
    await form.getByLabel('Title').fill('Recovered Selection');
    await panel.locator('[data-creation-action="retry-current"]').click();
    await expect(page.locator('[data-dialog-feedback]')).toContainText('Recovered Selection');

    const created = releasesTitled(db, 'Recovered Selection');
    expect(created).toHaveLength(1);
    expect(attachments(db, created[0].id)).toEqual([ids['a.png'], ids['c.png']]);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(bodies.map((post) => post.key.slice(0, 5))).toEqual(['cco1.', 'ccr1.']);
    const sent = new URLSearchParams(bodies[1].body).getAll('selectedAssetIds');
    expect(sent).toEqual([String(ids['a.png']), String(ids['c.png'])]);
    expect(pageErrors).toEqual([]);
  });
});

// ID-06-F1 (F2) — while the handoff's submission is unresolved, Escape only
// closes the dialog: the page, the draft and the recovery stay. With nothing
// unresolved, Escape still returns to Project Assets.
test('Releases handoff: Escape keeps an unresolved submission and its draft; otherwise returns to Project Assets', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl, control }) => {
    await page.goto(assetsUrl);
    await page.waitForFunction(() => document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');

    // Nothing submitted: the dismissal returns as before.
    await openHandoff(page, project, ids, ['a.png']);
    await waitForDiscovery(page, sessionKey(project));
    await expect(dialog).toBeVisible();
    await Promise.all([
      page.waitForURL((url) => url.pathname === `/projects/${project.id}/assets`),
      page.keyboard.press('Escape'),
    ]);

    await page.waitForFunction(() => document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    await openHandoff(page, project, ids, ['c.png', 'b.png']);
    await waitForDiscovery(page, sessionKey(project));
    await form.locator('input[name="title"]').fill('Handoff Escape Draft');
    control.drop = true;
    await dialog.getByRole('button', { name: 'Create release' }).click();
    const panel = dialog.locator('[data-creation-recovery]');
    await expect(panel).toContainText('Your draft is still here.');
    control.drop = false;
    await form.locator('input[name="title"]').fill('Handoff Escape Draft edited');

    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    // The return navigation is vetoed (give a queued navigation time to start).
    await page.waitForTimeout(300);
    expect(new URL(page.url()).pathname).toBe('/releases');

    await page.locator('[data-dialog-open="release-create-dialog"]').first().click();
    await expect(dialog).toBeVisible();
    await expect(form.locator('input[name="title"]')).toHaveValue('Handoff Escape Draft edited');
    await expect(panel).toBeVisible();
    await expect(panel.locator('[data-creation-action="check"]')).toBeVisible();
    // The existing recovery: the original is confirmed once, and the newer
    // edits stay in the draft beside it.
    await panel.locator('[data-creation-action="check"]').click();
    await expect(panel).toContainText('The original submission was created. Your newer changes are still here and have not been saved.');
    await expect(form.locator('input[name="title"]')).toHaveValue('Handoff Escape Draft edited');
    expect(new URL(page.url()).pathname).toBe('/releases');
    const created = releasesTitled(db, 'Handoff Escape Draft');
    expect(created).toHaveLength(1);
    expect(attachments(db, created[0].id)).toEqual([ids['c.png'], ids['b.png']]);
    await expect(panel.getByRole('link', { name: 'View result' })).toHaveAttribute('href', new RegExp(`^/releases/${created[0].id}(/assets)?$`));
    expect(releasesTitled(db, 'Handoff Escape Draft edited')).toHaveLength(0);
    expect(pageErrors).toEqual([]);
  });
});

// ID-06-F2 (F1) — a selection re-entered from the page after a reload follows
// the page: a mistaken one is corrected on Project Assets and the reopened
// dialog sends the corrected ids; Discard draft removes it. A selection this
// page submitted stays as it was, whatever the page selects afterwards.
test('Project Assets dialog: a re-entered selection can be corrected and discarded; a submitted one is kept', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl }) => {
    const ready = async () => {
      await page.waitForFunction(() => {
        const state = document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState;
        return state?.releaseCreateBound === true && Boolean(state.creation);
      });
      await waitForDiscovery(page, sessionKey(project));
    };
    const bodies = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && new URL(request.url()).pathname === '/releases') {
        bodies.push({ key: request.headers()['idempotency-key'] ?? null, body: request.postData() || '' });
      }
    });
    await page.goto(assetsUrl);
    await ready();
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');
    const panel = dialog.locator('[data-creation-recovery]');
    const summary = form.locator('[data-release-create-selection-summary]');
    const held = () => form.locator('input[type="hidden"][name="selectedAssetIds"]').evaluateAll(
      (inputs) => inputs.map((input) => input.value),
    );
    const select = async (names) => {
      for (const name of FILES) {
        const box = checkbox(page, ids[name]);
        if (names.includes(name)) await box.check({ force: true });
        else await box.uncheck({ force: true });
      }
    };
    const reopen = async () => {
      await trigger(page).click();
      await expect(dialog).toBeVisible();
    };
    const close = async () => {
      await page.keyboard.press('Escape');
      await expect(dialog).toBeHidden();
    };

    db.exec("CREATE TEMP TRIGGER id06f2_fail BEFORE INSERT ON releases BEGIN SELECT RAISE(ABORT, 'ID-06-F2 injected'); END");
    await select(['a.png', 'c.png']);
    await reopen();
    await form.getByLabel('Title').fill('Corrected Selection');
    await dialog.locator('[data-dialog-submit]').click();
    await expect(panel).toContainText('The original submission did not complete. Retrying it is safe.');

    // This page's own submitted draft keeps its selection across a close.
    await close();
    await select(['b.png']);
    await reopen();
    expect(await held()).toEqual([String(ids['a.png']), String(ids['c.png'])]);
    await close();

    await page.reload();
    await ready();
    db.exec('DROP TRIGGER temp.id06f2_fail');
    // A mistaken re-entry …
    await select(['b.png', 'c.png']);
    await reopen();
    await expect(panel).toContainText('The original submission may still complete.');
    expect(await held()).toEqual([String(ids['b.png']), String(ids['c.png'])]);
    // … corrected on the page without a reload.
    await close();
    await select(['a.png', 'c.png']);
    await reopen();
    expect(await held()).toEqual([String(ids['a.png']), String(ids['c.png'])]);
    await expect(summary).toHaveText('Creating a release from 2 selected assets.');

    // Discard draft removes the re-entered selection with the rest of the draft.
    await panel.locator('[data-creation-action="discard"]').click();
    await expect(panel).toContainText('Your draft was discarded.');
    expect(await held()).toEqual([]);
    await close();
    await reopen();
    expect(await held()).toEqual([String(ids['a.png']), String(ids['c.png'])]);

    await form.getByLabel('Title').fill('Corrected Selection');
    await panel.locator('[data-creation-action="retry-current"]').click();
    await expect(page.locator('[data-dialog-feedback]')).toContainText('Corrected Selection');
    const created = releasesTitled(db, 'Corrected Selection');
    expect(created).toHaveLength(1);
    expect(attachments(db, created[0].id)).toEqual([ids['a.png'], ids['c.png']]);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(bodies.map((post) => post.key.slice(0, 5))).toEqual(['cco1.', 'ccr1.']);
    expect(new URLSearchParams(bodies[1].body).getAll('selectedAssetIds'))
      .toEqual([String(ids['a.png']), String(ids['c.png'])]);
    expect(pageErrors).toEqual([]);
  });
});

// ID-06-F2 (F2) — reopening an unresolved handoff through the page's New
// Release keeps its Project Assets return destination, so once Cancel
// original submission succeeds, Escape returns there.
test('Releases handoff: reopened through New Release, the dialog still returns to Project Assets after Cancel', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ db, project, ids, assetsUrl }) => {
    await page.goto(assetsUrl);
    await page.waitForFunction(() => document.getElementById('release-create-dialog')?.__creatorCrateAppDialogState?.releaseCreateBound === true);
    await openHandoff(page, project, ids, ['b.png']);
    await waitForDiscovery(page, sessionKey(project));
    const dialog = page.locator('#release-create-dialog');
    const form = dialog.locator('#release-create-form');
    const panel = dialog.locator('[data-creation-recovery]');
    const returnTo = form.locator('input[name="returnTo"]');
    const assetsPath = `/projects/${project.id}/assets`;
    await expect(returnTo).toHaveValue(assetsPath);

    db.exec("CREATE TEMP TRIGGER id06f2_handoff BEFORE INSERT ON releases BEGIN SELECT RAISE(ABORT, 'ID-06-F2 injected'); END");
    await form.locator('input[name="title"]').fill('Handoff Cancelled');
    await dialog.getByRole('button', { name: 'Create release' }).click();
    await expect(panel).toContainText('The original submission did not complete. Retrying it is safe.');
    db.exec('DROP TRIGGER temp.id06f2_handoff');

    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await page.waitForTimeout(300);
    expect(new URL(page.url()).pathname).toBe('/releases');

    await page.locator('.page-heading [data-dialog-open="release-create-dialog"]').click();
    await expect(dialog).toBeVisible();
    await expect(returnTo).toHaveValue(assetsPath);
    await expect(form.locator('input[name="title"]')).toHaveValue('Handoff Cancelled');

    await panel.locator('[data-creation-action="close"]').click();
    await expect.poll(() => receipts(db).map((row) => row.state)).toEqual(['closed']);
    await expect(panel.locator('[data-creation-action="close"]')).toHaveCount(0);
    await expect(returnTo).toHaveValue(assetsPath);
    await Promise.all([
      page.waitForURL((url) => url.pathname === assetsPath),
      page.keyboard.press('Escape'),
    ]);
    expect(releasesTitled(db, 'Handoff Cancelled')).toHaveLength(0);
    expect(pageErrors).toEqual([]);
  });
});
