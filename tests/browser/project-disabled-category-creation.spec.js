import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';

// ID-07.2c — a Project's Manage Categories Add with the Enabled switch off
// goes through the shared creation controller: one keyed submission creates
// at most one disabled category, a lost answer keeps the operation and the
// draft until the identical retry resolves it (a replayed success, never a
// slug conflict), and the dialog body refreshes in place as before. With the
// switch on, Add is the existing unkeyed submission.

const TYPE = 'projects.asset-category.disabled.create';

// While `control.drop` names a path, every POST to it is answered by dropping
// the connection after the route ran (the category committed, the browser
// never hears about it).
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072c-browser-'));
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
    const project = app.locals.projectService.create({ title: 'Category Browser Host', status: 'tbd' });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    await run({
      origin: `http://127.0.0.1:${server.address().port}`,
      db,
      control,
      project,
      projectDir: path.join(projectsRoot, project.project_dir),
    });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const receipts = (db) => db.prepare(`SELECT operation_id, state FROM creation_operations
  WHERE operation_type = ? ORDER BY issued_at, operation_id`).all(TYPE);
const categoriesWithSlug = (db, projectId, slug) => db.prepare(`SELECT id, display_name, enabled
  FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?`).all(projectId, slug);
const identities = (db) => db.prepare('SELECT category_id, operation_id FROM project_asset_category_creation_operations').all();

function trackPosts(page, pathname) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === pathname) {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

const dialog = (page) => page.locator('#project-asset-category-management-dialog');
const addForm = (page) => page.locator('#project-category-management-add-form');

async function openManageCategories(page, origin, project) {
  await page.goto(`${origin}/projects/${project.id}/assets?manage_categories=1`);
  await expect(dialog(page)).toHaveAttribute('open', '');
  await expect(addForm(page)).toHaveAttribute('data-disabled-category-creation-operation', TYPE);
}

async function fillAdd(page, displayName, slug, { enabled }) {
  const form = addForm(page);
  await form.locator('#add-displayName').fill(displayName);
  await form.locator('#add-directorySlug').fill(slug);
  await form.locator('#add-enabled').setChecked(enabled, { force: true });
}

const clickAdd = (page) => addForm(page).getByRole('button', { name: 'Add', exact: true }).click();
const categoryRow = (page, slug) => dialog(page).locator('.category-management-slug code', { hasText: new RegExp(`^${slug}$`) });

test('a disabled Add is keyed, creates one category without a directory and refreshes the dialog in place', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project, projectDir }) => {
    await openManageCategories(page, origin, project);
    const posts = trackPosts(page, `/projects/${project.id}/asset-categories`);
    const url = page.url();
    await fillAdd(page, 'Keyed Disabled', 'keyed-disabled', { enabled: false });
    await clickAdd(page);
    await expect(categoryRow(page, 'keyed-disabled')).toHaveCount(1);
    await expect(dialog(page).locator('[data-category-management-status]')).toHaveText('Category added.');
    await expect(addForm(page).locator('#add-displayName')).toHaveValue('');
    expect(page.url()).toBe(url);
    expect(categoriesWithSlug(db, project.id, 'keyed-disabled')).toEqual([{ id: expect.any(Number), display_name: 'Keyed Disabled', enabled: 0 }]);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(identities(db)).toEqual([{ category_id: categoriesWithSlug(db, project.id, 'keyed-disabled')[0].id, operation_id: receipts(db)[0].operation_id }]);
    expect(fs.existsSync(path.join(projectDir, 'keyed-disabled'))).toBe(false);
    expect(posts).toHaveLength(1);
    expect(posts[0].key).toMatch(/^cco1\./);
  });
  expect(pageErrors).toEqual([]);
});

test('a lost answer keeps the draft; Add again replays the category instead of reporting a slug conflict', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, control, project }) => {
    await openManageCategories(page, origin, project);
    const routePath = `/projects/${project.id}/asset-categories`;
    const posts = trackPosts(page, routePath);
    const panel = addForm(page).locator('[data-creation-recovery]');
    control.drop = routePath;
    await fillAdd(page, 'Lost Disabled', 'lost-disabled', { enabled: false });
    await clickAdd(page);
    await expect(panel).toBeVisible();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    await expect(addForm(page).locator('#add-displayName')).toHaveValue('Lost Disabled');
    expect(categoriesWithSlug(db, project.id, 'lost-disabled')).toHaveLength(1);

    // While the earlier Add is unresolved, an enabled Add is held back.
    await addForm(page).locator('#add-enabled').setChecked(true, { force: true });
    await clickAdd(page);
    await expect(dialog(page).locator('[data-category-management-status]')).toContainText('An earlier submission here is not resolved yet');
    await addForm(page).locator('#add-enabled').setChecked(false, { force: true });

    control.drop = null;
    await clickAdd(page);
    await expect(categoryRow(page, 'lost-disabled')).toHaveCount(1);
    await expect(dialog(page).locator('[data-category-management-status]')).toHaveText('Category added.');
    await expect(dialog(page).locator('.field-error-message')).toHaveCount(0);
    expect(categoriesWithSlug(db, project.id, 'lost-disabled')).toHaveLength(1);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(new Set(posts.map((post) => post.key))).toEqual(new Set([posts[0].key]));
    expect(posts[0].key).toMatch(/^cco1\./);
    expect(identities(db)).toHaveLength(1);
  });
  expect(pageErrors).toEqual([]);
});

test('a genuine slug conflict is shown on its field with the draft kept', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project }) => {
    const existing = db.prepare('SELECT directory_slug FROM project_asset_categories WHERE project_id = ? ORDER BY display_order LIMIT 1')
      .pluck().get(project.id);
    await openManageCategories(page, origin, project);
    await fillAdd(page, 'Duplicate', existing, { enabled: false });
    await clickAdd(page);
    await expect(addForm(page).locator('#add-directorySlug-error'))
      .toHaveText('A category with this directory slug already exists in this project.');
    await expect(addForm(page).locator('#add-displayName')).toHaveValue('Duplicate');
    await expect(addForm(page).locator('#add-enabled')).not.toBeChecked();
    expect(receipts(db).map((row) => row.state)).toEqual(['rejected']);
    expect(identities(db)).toEqual([]);
  });
  expect(pageErrors).toEqual([]);
});

test('an enabled Add is the existing unkeyed submission and creates its directory', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project, projectDir }) => {
    await openManageCategories(page, origin, project);
    const posts = trackPosts(page, `/projects/${project.id}/asset-categories`);
    await fillAdd(page, 'Plain Enabled', 'plain-enabled', { enabled: true });
    await clickAdd(page);
    await expect(categoryRow(page, 'plain-enabled')).toHaveCount(1);
    expect(categoriesWithSlug(db, project.id, 'plain-enabled')).toEqual([{ id: expect.any(Number), display_name: 'Plain Enabled', enabled: 1 }]);
    expect(fs.statSync(path.join(projectDir, 'plain-enabled')).isDirectory()).toBe(true);
    expect(posts).toEqual([{ key: null }]);
    expect(receipts(db)).toEqual([]);
    expect(identities(db)).toEqual([]);
  });
  expect(pageErrors).toEqual([]);
});

// ID-07-F1a (F1): the body swapped in by a confirmed disabled Add binds a new
// host for its fresh form; the submitted form, not that new one, decides
// whether the draft was retired, so the next disabled Add is a new
// intentional creation.
test('a second disabled Add after a successful one creates another category', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, project }) => {
    await openManageCategories(page, origin, project);
    const posts = trackPosts(page, `/projects/${project.id}/asset-categories`);
    const status = dialog(page).locator('[data-category-management-status]');
    await fillAdd(page, 'First Disabled', 'first-disabled', { enabled: false });
    await clickAdd(page);
    await expect(categoryRow(page, 'first-disabled')).toHaveCount(1);
    await expect(status).toHaveText('Category added.');

    await fillAdd(page, 'Second Disabled', 'second-disabled', { enabled: false });
    await clickAdd(page);
    await expect(categoryRow(page, 'second-disabled')).toHaveCount(1);
    await expect(status).toHaveText('Category added.');
    await expect(addForm(page).locator('[data-creation-recovery]')).toBeHidden();
    expect(categoriesWithSlug(db, project.id, 'second-disabled')).toHaveLength(1);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
    expect(identities(db)).toHaveLength(2);
    expect(posts).toHaveLength(2);
    expect(new Set(posts.map((post) => post.key)).size).toBe(2);

    // An enabled Add afterwards is not held back either.
    await fillAdd(page, 'Third Enabled', 'third-enabled', { enabled: true });
    await clickAdd(page);
    await expect(categoryRow(page, 'third-enabled')).toHaveCount(1);
  });
  expect(pageErrors).toEqual([]);
});

// ID-07-F1a (F2): renaming an unrelated category while a disabled Add is
// unresolved replaces the dialog body but keeps the Add draft and its
// recovery panel; the same submission then resolves exactly once.
test('a rename while a disabled Add is unresolved keeps the draft and its recovery', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, control, project }) => {
    const other = db.prepare('SELECT id, directory_slug FROM project_asset_categories WHERE project_id = ? ORDER BY display_order LIMIT 1')
      .get(project.id);
    await openManageCategories(page, origin, project);
    const routePath = `/projects/${project.id}/asset-categories`;
    const panel = addForm(page).locator('[data-creation-recovery]');
    control.drop = routePath;
    await fillAdd(page, 'Held Disabled', 'held-disabled', { enabled: false });
    await clickAdd(page);
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    control.drop = null;

    const rename = dialog(page).locator(`#name-${other.id}`);
    await rename.fill('Renamed Neighbour');
    await rename.locator('xpath=..').getByRole('button', { name: 'Save name' }).click();
    await expect(dialog(page).locator(`#name-${other.id}`)).toHaveValue('Renamed Neighbour');
    await expect(dialog(page).locator('[data-category-management-status]')).not.toHaveText(/Saving/);
    expect(db.prepare('SELECT display_name FROM project_asset_categories WHERE id = ?').pluck().get(other.id)).toBe('Renamed Neighbour');

    await expect(addForm(page).locator('#add-displayName')).toHaveValue('Held Disabled');
    await expect(addForm(page).locator('#add-directorySlug')).toHaveValue('held-disabled');
    await expect(addForm(page).locator('#add-enabled')).not.toBeChecked();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");

    await clickAdd(page);
    await expect(categoryRow(page, 'held-disabled')).toHaveCount(1);
    await expect(dialog(page).locator('[data-category-management-status]')).toHaveText('Category added.');
    await expect(dialog(page).locator('.field-error-message')).toHaveCount(0);
    expect(categoriesWithSlug(db, project.id, 'held-disabled')).toHaveLength(1);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    expect(identities(db)).toHaveLength(1);
  });
  expect(pageErrors).toEqual([]);
});

// ID-07-F1a (F2): a reload forgets the draft (nothing of it is stored) but
// finds this browser's unconfirmed submission again from its stored id and
// reports its authoritative outcome, so the lost answer is never silently
// dropped; once acknowledged, the next disabled Add is a new creation.
test('after a reload an unconfirmed disabled Add is recovered and reported', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, db, control, project }) => {
    await openManageCategories(page, origin, project);
    const routePath = `/projects/${project.id}/asset-categories`;
    const panel = addForm(page).locator('[data-creation-recovery]');
    control.drop = routePath;
    await fillAdd(page, 'Reload Disabled', 'reload-disabled', { enabled: false });
    await clickAdd(page);
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    control.drop = null;
    const stored = await page.evaluate(() => JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage }));
    expect(stored).not.toContain('Reload Disabled');
    expect(stored).not.toContain('reload-disabled');

    await openManageCategories(page, origin, project);
    await expect(addForm(page).locator('#add-displayName')).toHaveValue('');
    await expect(panel).toContainText('The original submission was created.');
    await expect(categoryRow(page, 'reload-disabled')).toHaveCount(1);
    await panel.getByRole('button', { name: 'Dismiss' }).click();
    await expect(panel).toBeHidden();

    await fillAdd(page, 'After Reload', 'after-reload', { enabled: false });
    await clickAdd(page);
    await expect(categoryRow(page, 'after-reload')).toHaveCount(1);
    expect(categoriesWithSlug(db, project.id, 'reload-disabled')).toHaveLength(1);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);
  });
  expect(pageErrors).toEqual([]);
});
