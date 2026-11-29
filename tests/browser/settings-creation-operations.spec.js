import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';

// ID-07.2b — Settings → Tags "Create a tag" and Settings → Asset Categories
// "Add" through the shared creation controller. Each keyed submission creates
// at most one entity, a lost answer keeps the operation and the draft until
// the identical retry resolves it (a replayed success, never a naming
// conflict), and a genuine conflict is shown on its field with the draft kept.

const SURFACES = {
  tags: {
    path: '/settings/tags',
    session: 'settings:tags:create',
    type: 'settings.tag.create',
    notice: 'Tag created successfully.',
  },
  categories: {
    path: '/settings/asset-categories',
    session: 'settings:asset-category-defaults:create',
    type: 'settings.asset-category-default.create',
    notice: 'Asset category default added.',
  },
};

// While `control.drop` names a path, every POST to it is answered by dropping
// the connection after the route ran (the entity committed, the browser never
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072b-browser-'));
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
    app.locals.tagService.createTag({ name: 'Existing' });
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

const receipts = (db, type) => db.prepare(`SELECT operation_id, state FROM creation_operations
  WHERE operation_type = ? ORDER BY issued_at, operation_id`).all(type);
const tagsNamed = (db, name) => db.prepare('SELECT id FROM tags WHERE display_name = ?').all(name);
const categoriesWithSlug = (db, slug) => db.prepare('SELECT id, display_name, enabled FROM asset_category_defaults WHERE directory_slug = ?').all(slug);
const tagIdentities = (db) => db.prepare('SELECT tag_id, operation_id FROM tag_creation_operations').all();
const categoryIdentities = (db) => db.prepare('SELECT category_id, operation_id FROM asset_category_default_creation_operations').all();

function trackPosts(page, pathname) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === pathname) {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

async function openSurface(page, origin, surface) {
  await page.goto(`${origin}${surface.path}`);
  await page.waitForFunction((key) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(key)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, surface.session);
}

const tagForm = (page) => page.locator('#create-tag-form');
const categoryForm = (page) => page.locator('form[data-creation-operation="settings.asset-category-default.create"]');

async function createTag(page, name) {
  await tagForm(page).locator('#tag-name').fill(name);
  await tagForm(page).getByRole('button', { name: 'Create Tag' }).click();
}

async function addCategory(page, displayName, slug) {
  const form = categoryForm(page);
  await form.locator('#add-displayName').fill(displayName);
  await form.locator('#add-directorySlug').fill(slug);
  await form.getByRole('button', { name: 'Add', exact: true }).click();
}

test.describe('Settings → Tags', () => {
  test('a keyed Create creates one Tag and refreshes the page with its notice', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db }) => {
      await openSurface(page, origin, SURFACES.tags);
      const posts = trackPosts(page, SURFACES.tags.path);
      await createTag(page, 'Keyed Tag');
      await page.waitForURL('**/settings/tags?notice=tag_created');
      await expect(page.locator('.notice').first()).toContainText(SURFACES.tags.notice);
      await expect(page.locator('.settings-tag-name')).toHaveText(['Existing', 'Keyed Tag']);
      expect(tagsNamed(db, 'Keyed Tag')).toHaveLength(1);
      expect(receipts(db, SURFACES.tags.type)).toEqual([expect.objectContaining({ state: 'committed' })]);
      expect(tagIdentities(db)).toEqual([{ tag_id: tagsNamed(db, 'Keyed Tag')[0].id, operation_id: receipts(db, SURFACES.tags.type)[0].operation_id }]);
      expect(posts).toHaveLength(1);
      expect(posts[0].key).toMatch(/^cco1\./);
    });
    expect(pageErrors).toEqual([]);
  });

  test('a lost answer keeps the draft; Create again replays the Tag instead of reporting a conflict', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db, control }) => {
      await openSurface(page, origin, SURFACES.tags);
      const posts = trackPosts(page, SURFACES.tags.path);
      const panel = tagForm(page).locator('[data-creation-recovery]');
      control.drop = SURFACES.tags.path;
      await createTag(page, 'Lost Tag');
      await expect(panel).toBeVisible();
      await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
      await expect(tagForm(page).locator('#tag-name')).toHaveValue('Lost Tag');
      expect(tagsNamed(db, 'Lost Tag')).toHaveLength(1);
      expect(new URL(page.url()).search).toBe('');

      control.drop = null;
      await tagForm(page).getByRole('button', { name: 'Create Tag' }).click();
      await page.waitForURL('**/settings/tags?notice=tag_created');
      await expect(page.locator('.notice').first()).toContainText(SURFACES.tags.notice);
      await expect(page.locator('#tag-name')).toHaveValue('');
      await expect(page.locator('.field-error-message')).toHaveCount(0);
      expect(tagsNamed(db, 'Lost Tag')).toHaveLength(1);
      expect(receipts(db, SURFACES.tags.type)).toEqual([expect.objectContaining({ state: 'committed' })]);
      expect(new Set(posts.map((post) => post.key)).size).toBe(1);
      expect(tagIdentities(db)).toHaveLength(1);
    });
    expect(pageErrors).toEqual([]);
  });

  test('a genuine duplicate name is shown on the field with the draft kept; the corrected draft is a new Create', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db }) => {
      await openSurface(page, origin, SURFACES.tags);
      await createTag(page, ' existing ');
      const field = tagForm(page).locator('.settings-tags-name-field');
      await expect(field.locator('.field-error-message')).toHaveText('A tag with this name already exists.');
      await expect(field).toHaveClass(/field-error/);
      await expect(tagForm(page).locator('#tag-name')).toHaveAttribute('aria-invalid', 'true');
      await expect(tagForm(page).locator('#tag-name')).toHaveValue(' existing ');
      expect(new URL(page.url()).search).toBe('');
      expect(receipts(db, SURFACES.tags.type).map((row) => row.state)).toEqual(['rejected']);

      await createTag(page, 'Existing Two');
      await page.waitForURL('**/settings/tags?notice=tag_created');
      expect(tagsNamed(db, 'Existing Two')).toHaveLength(1);
      expect(receipts(db, SURFACES.tags.type).map((row) => row.state)).toEqual(['rejected', 'committed']);
    });
    expect(pageErrors).toEqual([]);
  });
});

test.describe('Settings → Asset Categories', () => {
  test('a keyed Add creates one default category and refreshes the page with its notice', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db }) => {
      await openSurface(page, origin, SURFACES.categories);
      const posts = trackPosts(page, SURFACES.categories.path);
      await addCategory(page, 'Keyed Category', 'keyed-category');
      await page.waitForURL('**/settings/asset-categories?notice=category_added');
      await expect(page.locator('.notice').first()).toContainText(SURFACES.categories.notice);
      await expect(page.locator('[data-category-slug="keyed-category"]')).toHaveCount(1);
      expect(categoriesWithSlug(db, 'keyed-category')).toEqual([{ id: expect.any(Number), display_name: 'Keyed Category', enabled: 1 }]);
      expect(receipts(db, SURFACES.categories.type)).toEqual([expect.objectContaining({ state: 'committed' })]);
      expect(categoryIdentities(db)).toHaveLength(1);
      expect(posts).toHaveLength(1);
      expect(posts[0].key).toMatch(/^cco1\./);
    });
    expect(pageErrors).toEqual([]);
  });

  test('a lost answer keeps the draft; Add again replays the category instead of reporting a slug conflict', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db, control }) => {
      await openSurface(page, origin, SURFACES.categories);
      const posts = trackPosts(page, SURFACES.categories.path);
      const form = categoryForm(page);
      const panel = form.locator('[data-creation-recovery]');
      control.drop = SURFACES.categories.path;
      await addCategory(page, 'Lost Category', 'lost-category');
      await expect(panel).toBeVisible();
      await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
      await expect(form.locator('#add-displayName')).toHaveValue('Lost Category');
      await expect(form.locator('#add-directorySlug')).toHaveValue('lost-category');
      expect(categoriesWithSlug(db, 'lost-category')).toHaveLength(1);

      control.drop = null;
      await form.getByRole('button', { name: 'Add', exact: true }).click();
      await page.waitForURL('**/settings/asset-categories?notice=category_added');
      await expect(page.locator('.notice').first()).toContainText(SURFACES.categories.notice);
      expect(categoriesWithSlug(db, 'lost-category')).toHaveLength(1);
      expect(receipts(db, SURFACES.categories.type)).toEqual([expect.objectContaining({ state: 'committed' })]);
      expect(new Set(posts.map((post) => post.key)).size).toBe(1);
    });
    expect(pageErrors).toEqual([]);
  });

  test('a genuine duplicate slug is shown on its field with the draft kept', async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, db }) => {
      await openSurface(page, origin, SURFACES.categories);
      await addCategory(page, 'Taken', 'taken-slug');
      await page.waitForURL('**/settings/asset-categories?notice=category_added');
      await openSurface(page, origin, SURFACES.categories);
      await addCategory(page, 'Another', 'taken-slug');
      const form = categoryForm(page);
      await expect(form.locator('#add-directorySlug-error')).toHaveText('A category with this directory slug already exists.');
      await expect(form.locator('#add-directorySlug')).toHaveAttribute('aria-invalid', 'true');
      await expect(form.locator('#add-displayName')).toHaveValue('Another');
      expect(new URL(page.url()).search).toBe('');
      expect(categoriesWithSlug(db, 'taken-slug')).toHaveLength(1);
      expect(receipts(db, SURFACES.categories.type).map((row) => row.state)).toEqual(['committed', 'rejected']);
    });
    expect(pageErrors).toEqual([]);
  });
});
