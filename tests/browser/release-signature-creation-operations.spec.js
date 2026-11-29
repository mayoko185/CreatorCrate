import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { createApp } from '../../src/app.js';
import { openDatabase, closeDatabase, runMigrations } from '../../src/db.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import { createReleaseRepository } from '../../src/data/release-repository.js';

// ID-07.2a — Add signature in Manage Signatures through the shared creation
// controller, on the maintained surfaces that render the dialog. Each keyed
// Add creates at most one signature, a lost answer keeps the operation and
// the draft until the identical retry resolves it, and two intentional Adds
// of identical content are two signatures.

const SESSION_KEY = 'release-signatures:add';
const SIGNATURES_PATH = '/settings/release-signatures';

// While `control.drop` is set, every POST of Add signature is answered by
// dropping the connection after the route ran (the signature committed, the
// browser never hears about it). Chromium may itself resend a POST once on a
// reset reused connection (same Idempotency-Key, so a replay).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.drop && req.method === 'POST' && req.path === SIGNATURES_PATH) {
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072a-browser-'));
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
    app.locals.releaseSignatureSettingsService.add({ name: 'Existing', body: 'Existing body' });
    const project = app.locals.projectService.create({ title: 'Signature creation project' });
    const release = createReleaseRepository(db).create({ projectId: project.id, title: 'Signature release', description: '', notes: '' });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    await run({ origin: `http://127.0.0.1:${server.address().port}`, app, db, control, release });
  } finally {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const catalogue = (app) => app.locals.releaseSignatureSettingsService.getConfiguration();
const named = (app, name) => catalogue(app).entries.filter((entry) => entry.name === name);
const receipts = (db) => db.prepare(`SELECT operation_id, state FROM creation_operations
  WHERE operation_type = 'releases.signature.create' ORDER BY issued_at, operation_id`).all();
const identities = (db) => db.prepare('SELECT signature_id, operation_id FROM release_signature_creation_operations ORDER BY id').all();

function trackAddPosts(page) {
  const posts = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === SIGNATURES_PATH) {
      posts.push({ key: request.headers()['idempotency-key'] ?? null });
    }
  });
  return posts;
}

async function openManager(page, opener) {
  await opener(page);
  const manager = page.locator('#release-signatures-dialog');
  await expect(manager).toBeVisible();
  await page.waitForFunction((key) => {
    const state = window.__creatorCrateCreationOperations?.sessions?.get(key)?.discoveryState?.();
    return state === 'complete' || state === 'unresolved';
  }, SESSION_KEY);
  return manager;
}

const fromReleasesIndex = async (page) => {
  await page.locator('[data-dialog-open="release-create-dialog"]').first().click();
  await page.locator('#release-create-form').getByRole('button', { name: 'Manage signatures' }).click();
};
const fromReleaseDetail = async (page) => {
  await page.locator('[data-release-edit-id]').first().click();
  await page.locator('#release-edit-form').getByRole('button', { name: 'Manage signatures' }).click();
};
const fromStandaloneForm = async (page) => {
  await page.locator('#release-form').getByRole('button', { name: 'Manage signatures' }).click();
};

async function addSignature(manager, name, body) {
  await manager.locator('#release-signatures-add-name').fill(name);
  await manager.locator('#release-signatures-add-body').fill(body);
  await manager.getByRole('button', { name: 'Add', exact: true }).click();
}

for (const [label, pathOf, opener] of [
  ['Releases', () => '/releases', fromReleasesIndex],
  ['Release Detail', (release) => `/releases/${release.id}`, fromReleaseDetail],
  ['standalone New Release', () => '/releases/new', fromStandaloneForm],
]) {
  test(`${label}: a keyed Add creates one signature and refreshes the list and picker`, async ({ page }) => {
    const pageErrors = [];
    page.on('pageerror', (error) => pageErrors.push(error.message));
    await withApp(async ({ origin, app, db, release }) => {
      await page.goto(`${origin}${pathOf(release)}`);
      const posts = trackAddPosts(page);
      const manager = await openManager(page, opener);
      await addSignature(manager, 'Keyed', 'Keyed body');
      const cards = manager.locator('[data-release-signature-item]');
      await expect(cards).toHaveCount(2);
      await expect(cards.last().locator('[name="name"]')).toHaveValue('Keyed');
      await expect(manager.locator('[data-dialog-status]')).toHaveText('Signature added.');
      await expect(manager.locator('#release-signatures-add-name')).toHaveValue('');
      await expect(manager.locator('#release-signatures-add-body')).toHaveValue('');
      await expect(manager.locator('[data-creation-recovery]')).toBeHidden();
      const [created] = named(app, 'Keyed');
      expect(named(app, 'Keyed')).toHaveLength(1);
      expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
      expect(identities(db)).toEqual([{ signature_id: created.id, operation_id: receipts(db)[0].operation_id }]);
      expect(posts).toHaveLength(1);
      expect(posts[0].key).toMatch(/^cco1\./);
      // The release form's signature picker follows the refreshed catalogue.
      await expect(page.locator(`[data-release-signature-field] select option[value="${created.id}"]`).first()).toHaveCount(1);
      // The default control lists it too (existing reconcile behavior).
      await expect(manager.locator(`[data-release-signature-default-form] select option[value="${created.id}"]`)).toHaveCount(1);
    });
    expect(pageErrors).toEqual([]);
  });
}

test('a lost answer keeps the draft and the operation; Add again resolves it without a second signature', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, app, db, control }) => {
    await page.goto(`${origin}/releases`);
    const posts = trackAddPosts(page);
    const manager = await openManager(page, fromReleasesIndex);
    const panel = manager.locator('[data-creation-recovery]');

    control.drop = true;
    await addSignature(manager, 'Lost', 'Lost body');
    await expect(panel).toBeVisible();
    await expect(panel).toContainText("We couldn't confirm whether your submission was completed.");
    expect(named(app, 'Lost')).toHaveLength(1);
    await expect(manager.locator('#release-signatures-add-name')).toHaveValue('Lost');
    await expect(manager.locator('#release-signatures-add-body')).toHaveValue('Lost body');
    await expect(manager.locator('[data-dialog-status]')).not.toHaveText(/Could not/);
    await expect(manager.locator('[data-release-signature-item]')).toHaveCount(1);

    // Closing and reopening keeps the uncertain Add's draft and panel.
    await manager.getByRole('button', { name: 'Close Manage signatures' }).click();
    await expect(manager).toBeHidden();
    await page.locator('#release-create-form').getByRole('button', { name: 'Manage signatures' }).click();
    await expect(manager.locator('#release-signatures-add-name')).toHaveValue('Lost');
    await expect(panel).toBeVisible();

    // Add again resends the identical original under its key; nothing new.
    control.drop = false;
    await manager.getByRole('button', { name: 'Add', exact: true }).click();
    await expect(manager.locator('[data-release-signature-item]')).toHaveCount(2);
    await expect(manager.locator('#release-signatures-add-name')).toHaveValue('');
    await expect(panel).toBeHidden();
    expect(named(app, 'Lost')).toHaveLength(1);
    expect(receipts(db)).toEqual([expect.objectContaining({ state: 'committed' })]);
    const keys = new Set(posts.map((post) => post.key));
    expect(keys.size).toBe(1);
    expect(identities(db)).toHaveLength(1);
  });
  expect(pageErrors).toEqual([]);
});

test('two intentional Adds of identical content are two signatures; a refusal keeps the draft', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await withApp(async ({ origin, app, db }) => {
    await page.goto(`${origin}/releases`);
    const posts = trackAddPosts(page);
    const manager = await openManager(page, fromReleasesIndex);
    const cards = manager.locator('[data-release-signature-item]');
    await addSignature(manager, 'Twin', 'Same body');
    await expect(cards).toHaveCount(2);
    await addSignature(manager, 'Twin', 'Same body');
    await expect(cards).toHaveCount(3);
    const twins = named(app, 'Twin');
    expect(twins).toHaveLength(2);
    expect(twins[0].id).not.toBe(twins[1].id);
    expect(new Set(posts.map((post) => post.key)).size).toBe(2);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed']);

    // A server-side refusal (name of spaces passes the browser's `required`).
    await addSignature(manager, '   ', 'Refused body');
    await expect(manager.locator('[data-dialog-status]')).toHaveText('Name must be 1 to 100 characters.');
    await expect(manager.locator('#release-signatures-add-body')).toHaveValue('Refused body');
    await expect(cards).toHaveCount(3);
    expect(receipts(db).map((row) => row.state)).toEqual(['committed', 'committed', 'rejected']);
    // The corrected draft is a new intentional Add.
    await manager.locator('#release-signatures-add-name').fill('Corrected');
    await manager.getByRole('button', { name: 'Add', exact: true }).click();
    await expect(cards).toHaveCount(4);
    expect(named(app, 'Corrected')).toEqual([{ id: expect.any(String), name: 'Corrected', body: 'Refused body' }]);
  });
  expect(pageErrors).toEqual([]);
});
