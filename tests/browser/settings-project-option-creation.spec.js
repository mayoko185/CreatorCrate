import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import {
  PROJECT_STATUS_CATALOGUE_KEY,
  PROJECT_TYPE_CATALOGUE_KEY,
} from '../../src/services/project-option-catalogue-service.js';

// ID-07.2d — Settings → Defaults Project Status / Project Type "Add" through
// the shared creation controller. A keyed Add creates at most one option and
// refreshes its editor region in place; a lost answer keeps the operation and
// the draft until the identical retry resolves it (a replayed success, never
// the duplicate-name refusal); a genuine duplicate shows the existing
// validation region with the draft kept.

const TYPE = 'settings.project-option.create';
const CATALOGUES = [
  ['status', PROJECT_STATUS_CATALOGUE_KEY],
  ['project-type', PROJECT_TYPE_CATALOGUE_KEY],
];

// While `control.drop` names a path, every POST to it is answered by dropping
// the connection after the route ran (the option committed, the browser never
// hears about it).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.drop && req.method === 'POST' && req.path === control.drop) {
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
    }
    next();
  });
  return router;
}

async function withApp(run) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072d-browser-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot); fs.mkdirSync(appDataRoot);
  const db = openDatabase(path.join(root, 'test.db'));
  const control = { drop: null };
  let server;
  try {
    runMigrations(db, fileURLToPath(new URL('../../migrations', import.meta.url)));
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot, authState: { csrfPepper }, creationOperationIntegrationRouter: responseDropper(control),
    });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    await run({ origin: `http://127.0.0.1:${server.address().port}`, db, control });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const entries = (db, key, value) => JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key))
  .entries.filter((entry) => entry.value === value);
const receipts = (db) => db.prepare(`SELECT operation_id, state, outcome_code FROM creation_operations
  WHERE operation_type = ? ORDER BY issued_at, operation_id`).all(TYPE);
const identities = (db) => db.prepare('SELECT catalogue, option_value FROM project_option_creation_operations ORDER BY id').all();

function trackPosts(page, routeId) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === `/settings/defaults/project-options/${routeId}/add`) {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

const region = (page, routeId) => page.locator(`[data-settings-project-option-editor="${routeId}"]`);
const addForm = (page, routeId) => region(page, routeId).locator('[data-project-option-add-form]');
const card = (page, routeId, value) => region(page, routeId).locator(`[data-project-option-value="${value}"]`);

async function add(page, routeId, name) {
  await addForm(page, routeId).locator('[name="name"]').fill(name);
  await addForm(page, routeId).locator('button[type="submit"]').click();
}

for (const [routeId, key] of CATALOGUES) {
  test.describe(`Settings → Defaults ${routeId} Add`, () => {
    test('a lost answer keeps the draft; Add again replays the option instead of reporting a duplicate', async ({ page }) => {
      const pageErrors = [];
      page.on('pageerror', (error) => pageErrors.push(error.message));
      await withApp(async ({ origin, db, control }) => {
        await page.goto(`${origin}/settings/defaults`);
        const posts = trackPosts(page, routeId);
        const panel = addForm(page, routeId).locator('[data-creation-recovery]');
        control.drop = `/settings/defaults/project-options/${routeId}/add`;
        await add(page, routeId, 'Lost Option');
        await expect(panel).toBeVisible();
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('Lost Option');
        await expect(card(page, routeId, 'lost-option')).toHaveCount(0);
        expect(entries(db, key, 'lost-option')).toHaveLength(1);

        control.drop = null;
        await addForm(page, routeId).locator('button[type="submit"]').click();
        await expect(card(page, routeId, 'lost-option')).toBeVisible();
        await expect(region(page, routeId).locator('[data-project-option-feedback]'))
          .toHaveAttribute('data-project-option-feedback-code', 'SUCCESS');
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('');
        await expect(addForm(page, routeId).locator('[data-creation-recovery]')).toBeHidden();
        expect(entries(db, key, 'lost-option')).toHaveLength(1);
        expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
        expect(posts.length).toBe(2);
        expect(new Set(posts.map((post) => post.key)).size).toBe(1);
        expect(identities(db)).toHaveLength(1);

        // The next Add here is a new intentional submission: a genuine
        // duplicate shows the existing validation region, draft kept.
        await add(page, routeId, 'Lost Option');
        await expect(region(page, routeId).locator('[data-project-option-feedback]'))
          .toHaveAttribute('data-project-option-feedback-code', 'VALIDATION_ERROR');
        await expect(region(page, routeId).locator('[data-project-option-feedback]'))
          .toContainText('An option with value "lost-option" already exists.');
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('Lost Option');
        expect(entries(db, key, 'lost-option')).toHaveLength(1);
        expect(receipts(db).map((row) => [row.state, row.outcome_code]))
          .toEqual(expect.arrayContaining([['committed', null], ['rejected', 'OPTION_NAME_TAKEN']]));
        expect(receipts(db)).toHaveLength(2);
        expect(new Set(posts.map((post) => post.key)).size).toBe(2);

        // A corrected draft is accepted as another new option.
        await add(page, routeId, 'Second Option');
        await expect(card(page, routeId, 'second-option')).toBeVisible();
        expect(identities(db)).toHaveLength(2);
      });
      expect(pageErrors).toEqual([]);
    });
  });
}

// ID-07-F1a (F2): deleting an unrelated option while a keyed Add is
// unresolved replaces the editor region but keeps the Add draft and its
// recovery panel; the same submission then resolves exactly once. A reload
// forgets the draft (nothing of it is stored) yet recovers the submission
// from its stored id and reports its outcome.
function withSpareOption(db, key, value) {
  const document = JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key));
  document.entries.push({ value, label: 'Spare Neighbour', color: '#123456' });
  db.prepare('UPDATE app_meta SET value = ? WHERE key = ?').run(JSON.stringify(document), key);
}

for (const [routeId, key] of CATALOGUES) {
  test.describe(`Settings → Defaults ${routeId} Add draft across region replacement`, () => {
    test('deleting another option while Add is unresolved keeps the draft and its recovery', async ({ page }) => {
      const pageErrors = [];
      page.on('pageerror', (error) => pageErrors.push(error.message));
      await withApp(async ({ origin, db, control }) => {
        withSpareOption(db, key, 'spare-neighbour');
        await page.goto(`${origin}/settings/defaults`);
        const posts = trackPosts(page, routeId);
        const panel = addForm(page, routeId).locator('[data-creation-recovery]');
        control.drop = `/settings/defaults/project-options/${routeId}/add`;
        await add(page, routeId, 'Held Option');
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
        control.drop = null;

        await card(page, routeId, 'spare-neighbour').locator('[data-project-option-delete]').click();
        await page.locator('#app-confirmation-dialog [data-app-dialog-confirmation-confirm]').click();
        await expect(card(page, routeId, 'spare-neighbour')).toHaveCount(0);
        expect(entries(db, key, 'spare-neighbour')).toHaveLength(0);
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('Held Option');
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");

        await addForm(page, routeId).locator('button[type="submit"]').click();
        await expect(card(page, routeId, 'held-option')).toBeVisible();
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('');
        await expect(addForm(page, routeId).locator('[data-creation-recovery]')).toBeHidden();
        expect(entries(db, key, 'held-option')).toHaveLength(1);
        expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
        expect(new Set(posts.map((post) => post.key)).size).toBe(1);

        // The next Add is a new intentional creation.
        await add(page, routeId, 'Next Option');
        await expect(card(page, routeId, 'next-option')).toBeVisible();
        expect(identities(db)).toHaveLength(2);
      });
      expect(pageErrors).toEqual([]);
    });

    test('reordering the catalogue while Add is unresolved keeps the draft and its recovery', async ({ page }) => {
      const pageErrors = [];
      page.on('pageerror', (error) => pageErrors.push(error.message));
      await withApp(async ({ origin, db }) => {
        await page.goto(`${origin}/settings/defaults`);
        const posts = trackPosts(page, routeId);
        const panel = addForm(page, routeId).locator('[data-creation-recovery]');
        // The Add never reaches the server, so the catalogue the reorder
        // submits is still complete and the reorder itself succeeds.
        const addUrl = `**/settings/defaults/project-options/${routeId}/add`;
        await page.route(addUrl, (route) => route.abort('connectionreset'));
        await add(page, routeId, 'Reordered Option');
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
        await page.unroute(addUrl);

        const cards = region(page, routeId).locator('[data-project-option-card]');
        const order = () => cards.evaluateAll((nodes) => nodes.map((node) => node.dataset.projectOptionValue));
        const before = await order();
        const reordered = page.waitForResponse((response) => response.request().method() === 'POST'
          && new URL(response.url()).pathname === `/settings/defaults/project-options/${routeId}/reorder`);
        await cards.last().focus();
        await page.keyboard.press('Home');
        expect((await reordered).status()).toBeLessThan(400);
        const expected = [before.at(-1), ...before.slice(0, -1)];
        await expect.poll(order).toEqual(expected);
        await expect(region(page, routeId).locator('[data-project-option-list]')).not.toHaveAttribute('aria-busy', 'true');
        expect(JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key))
          .entries.map((entry) => entry.value))
          .toEqual(expected);
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('Reordered Option');
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");

        await addForm(page, routeId).locator('button[type="submit"]').click();
        await expect(card(page, routeId, 'reordered-option')).toBeVisible();
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('');
        await expect(addForm(page, routeId).locator('[data-creation-recovery]')).toBeHidden();
        expect(entries(db, key, 'reordered-option')).toHaveLength(1);
        expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
        expect(new Set(posts.map((post) => post.key)).size).toBe(1);
      });
      expect(pageErrors).toEqual([]);
    });

    test('after a reload an unconfirmed Add is recovered and reported', async ({ page }) => {
      const pageErrors = [];
      page.on('pageerror', (error) => pageErrors.push(error.message));
      await withApp(async ({ origin, db, control }) => {
        await page.goto(`${origin}/settings/defaults`);
        const panel = addForm(page, routeId).locator('[data-creation-recovery]');
        control.drop = `/settings/defaults/project-options/${routeId}/add`;
        await add(page, routeId, 'Reload Option');
        await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
        control.drop = null;
        const stored = await page.evaluate(() => JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage }));
        expect(stored).not.toContain('Reload Option');

        await page.goto(`${origin}/settings/defaults`);
        await expect(addForm(page, routeId).locator('[name="name"]')).toHaveValue('');
        await expect(panel).toContainText('The original submission was created.');
        await expect(card(page, routeId, 'reload-option')).toBeVisible();
        await panel.getByRole('button', { name: 'Dismiss' }).click();
        await expect(panel).toBeHidden();

        await add(page, routeId, 'After Reload');
        await expect(card(page, routeId, 'after-reload')).toBeVisible();
        expect(entries(db, key, 'reload-option')).toHaveLength(1);
        expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
      });
      expect(pageErrors).toEqual([]);
    });
  });
}
