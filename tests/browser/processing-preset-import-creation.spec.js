// ID-07.3 — Import presets in the real Convert, Workflow Prompt and Watermark
// dialogs runs through the shared creation controller: a keyed JSON request
// carrying the normalized bundle, the existing import summary on success, a
// new key for every intentional import (collision renaming unchanged), and a
// lost response kept on the import recovery panel and replayed — never
// imported twice — including after a reload.
import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { build } from 'vite';
import { createApp } from '../../src/app.js';
import { createAssetManifest } from '../../src/asset-manifest.js';
import { ensureAuthEnablement } from '../../src/auth/auth-state.js';
import { closeDatabase, openDatabase, runMigrations } from '../../src/db.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../../migrations', import.meta.url));
const IMPORT_PATH = '/processing/presets/import';
const DIALOGS = Object.freeze({
  convert: 'processing-convert-dialog',
  'workflow-prompt': 'processing-workflow-dialog',
  watermark: 'processing-watermark-dialog',
});
const BUNDLES = Object.freeze({
  convert: {
    creatorcrate: 'processing-presets', version: 1, operationType: 'convert',
    presets: [
      { displayName: 'Imported One', config: { format: 'webp', quality: 80, originalHandling: 'move' } },
      { displayName: 'Imported Two', config: { format: 'jpg', quality: 90, originalHandling: 'keep' } },
    ],
  },
  'workflow-prompt': {
    creatorcrate: 'processing-presets', version: 2, operationType: 'workflow-prompt',
    presets: [
      { displayName: 'Imported One', config: { positive: [{ type: 'remove', text: 'masterwork, ' }], negative: [] } },
      { displayName: 'Imported Two', config: { positive: [], negative: [{ type: 'prepend', text: 'extra, ' }] } },
    ],
  },
  watermark: {
    creatorcrate: 'processing-presets', version: 1, operationType: 'watermark',
    presets: [
      { displayName: 'Imported One', config: { mode: 'patreon', position: 'bl', opacity: 1, primaryFormat: 'png', outputCategorySlug: 'wm' } },
      { displayName: 'Imported Two', config: { mode: 'patreon', position: 'br', opacity: 0.5, primaryFormat: 'png', outputCategorySlug: 'wm' } },
    ],
  },
});

let buildRoot;
let viteDistRoot;
let assetManifest;

test.beforeAll(async () => {
  buildRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id073-browser-build-'));
  viteDistRoot = path.join(buildRoot, 'client');
  await build({ build: { outDir: viteDistRoot }, logLevel: 'silent' });
  assetManifest = createAssetManifest({
    distRoot: viteDistRoot,
    manifestPath: path.join(viteDistRoot, '.vite', 'manifest.json'),
  });
});

test.afterAll(() => {
  if (buildRoot) fs.rmSync(buildRoot, { recursive: true, force: true });
});

async function createFixture(page) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id073-browser-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openDatabase(path.join(root, 'test.db'));
  let server;
  const close = async () => {
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
      server = null;
    }
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  };
  try {
    runMigrations(db, MIGRATIONS_DIR);
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot, assetManifest, useViteAssets: true, viteDistRoot, authState: { csrfPepper },
    });
    const project = app.locals.projectService.create({ title: 'Preset Import Creation', status: 'tbd' });
    await sharp({ create: { width: 12, height: 12, channels: 4, background: '#336699' } })
      .png().toFile(path.join(projectsRoot, project.project_dir, 'final', 'source.png'));
    app.locals.assetScanner.scanProjectAssets(project.id);
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const baseURL = `http://127.0.0.1:${server.address().port}`;
    await page.goto(`${baseURL}/projects/${project.id}/assets?view=list`, { waitUntil: 'domcontentloaded' });
    await page.locator('.asset-select-checkbox').first().setChecked(true);
    return {
      presets: () => db.prepare(`
        SELECT operation_type, display_name FROM processing_presets WHERE system_key IS NULL ORDER BY id
      `).all(),
      batches: () => db.prepare('SELECT operation_type, imported_count, renamed_count FROM processing_preset_import_batches ORDER BY id').all(),
      close,
    };
  } catch (error) {
    await close();
    throw error;
  }
}

async function openDialog(page, operationType) {
  const id = DIALOGS[operationType];
  await page.locator(`[data-dialog-open="${id}"]:visible`).first().click();
  const dialog = page.locator(`#${id}`);
  await expect(dialog).toBeVisible();
  return dialog;
}

function importResponse(page) {
  return page.waitForResponse((response) => response.request().method() === 'POST'
    && new URL(response.url()).pathname === IMPORT_PATH);
}

async function chooseBundle(dialog, operationType) {
  await dialog.locator('[data-processing-preset-import-input]').setInputFiles({
    name: `${operationType}-presets.json`,
    mimeType: 'application/json',
    buffer: Buffer.from(JSON.stringify(BUNDLES[operationType])),
  });
}

async function listedNames(dialog) {
  return dialog.locator('[data-processing-preset-select] option').evaluateAll((options) => options.map((option) => option.textContent.trim()));
}

test('Import presets is keyed in all three dialogs; each intentional import gets a new key and renames as before', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    for (const operationType of Object.keys(DIALOGS)) {
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.locator('.asset-select-checkbox').first().setChecked(true);
      const dialog = await openDialog(page, operationType);
      const keys = [];
      for (const expected of ['Imported 2 presets.', 'Imported 2 presets. 2 renamed to avoid name conflicts.']) {
        const answered = importResponse(page);
        await chooseBundle(dialog, operationType);
        const response = await answered;
        const request = response.request();
        keys.push(request.headers()['idempotency-key']);
        expect(JSON.parse(request.postData())).toMatchObject({ operationType, presets: [{ displayName: 'Imported One' }, { displayName: 'Imported Two' }] });
        expect(response.status(), `${operationType} ${await response.text()}`).toBe(201);
        await expect(dialog.locator('[data-processing-status]')).toHaveText(expected);
      }
      expect(keys[0], operationType).toBeTruthy();
      expect(keys[1], operationType).toBeTruthy();
      expect(keys[0]).not.toBe(keys[1]);
      await expect.poll(() => listedNames(dialog)).toEqual(expect.arrayContaining([
        'Imported One', 'Imported Two', 'Imported One (1)', 'Imported Two (1)',
      ]));
      await expect(dialog.locator('[data-processing-preset-import-recovery]')).toBeHidden();
      await expect(dialog.locator('[data-processing-error]')).toBeHidden();
    }
    expect(fixture.batches()).toEqual(Object.keys(DIALOGS).flatMap((operationType) => [
      { operation_type: operationType, imported_count: 2, renamed_count: 0 },
      { operation_type: operationType, imported_count: 2, renamed_count: 2 },
    ]));
    expect(fixture.presets()).toHaveLength(12);
  } finally {
    await fixture.close();
  }
});

test('a lost import response is recovered on the panel and replayed, never imported twice', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'workflow-prompt');
    let dropped = 0;
    await page.route(`**${IMPORT_PATH}`, async (route) => {
      if (route.request().method() !== 'POST' || dropped > 0) return route.fallback();
      dropped += 1;
      // The server commits; the browser never sees the answer.
      await route.fetch();
      return route.abort('connectionreset');
    });
    await chooseBundle(dialog, 'workflow-prompt');
    const panel = dialog.locator('[data-processing-preset-import-recovery]');
    await expect(panel).toBeVisible();
    expect(dropped).toBe(1);
    expect(fixture.presets()).toHaveLength(2);
    await expect(dialog.locator('[data-processing-error]')).toBeHidden();

    const retried = importResponse(page);
    await panel.locator('[data-creation-action="retry"]').click();
    const response = await retried;
    expect(response.status()).toBe(200);
    expect(response.headers()['idempotency-replayed']).toBe('true');
    await expect(dialog.locator('[data-processing-status]')).toHaveText('Imported 2 presets.');
    await expect(panel).toBeHidden();
    await expect.poll(() => listedNames(dialog)).toEqual(expect.arrayContaining(['Imported One', 'Imported Two']));
    expect(fixture.presets()).toEqual([
      { operation_type: 'workflow-prompt', display_name: 'Imported One' },
      { operation_type: 'workflow-prompt', display_name: 'Imported Two' },
    ]);
    expect(fixture.batches()).toHaveLength(1);
  } finally {
    await fixture.close();
  }
});

test('after a reload an unresolved import is found again and confirmed without importing again', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    let dialog = await openDialog(page, 'convert');
    await page.route(`**${IMPORT_PATH}`, async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      await route.fetch();
      return route.abort('connectionreset');
    });
    await chooseBundle(dialog, 'convert');
    await expect(dialog.locator('[data-processing-preset-import-recovery]')).toBeVisible();
    await page.unroute(`**${IMPORT_PATH}`);
    expect(fixture.presets()).toHaveLength(2);

    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.locator('.asset-select-checkbox').first().setChecked(true);
    dialog = await openDialog(page, 'convert');
    const panel = dialog.locator('[data-processing-preset-import-recovery]');
    // Discovery confirms the original import from the server: it is reported
    // as created (nothing to retry), and the imported presets are listed.
    await expect(panel).toBeVisible();
    await expect(panel).toContainText('The original submission was created.');
    await expect(panel.locator('[data-creation-action="retry"]')).toHaveCount(0);
    await expect.poll(() => listedNames(dialog)).toEqual(expect.arrayContaining(['Imported One', 'Imported Two']));
    await panel.locator('[data-creation-action="acknowledge"]').click();
    await expect(panel).toBeHidden();
    expect(fixture.presets()).toHaveLength(2);
    expect(fixture.batches()).toEqual([{ operation_type: 'convert', imported_count: 2, renamed_count: 0 }]);
  } finally {
    await fixture.close();
  }
});

// ID-07-F1b — Check result after a lost import reports the original counts
// from the committed import, without importing again.
test('Check result after a lost import response reports the original imported and renamed counts', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    const first = importResponse(page);
    await chooseBundle(dialog, 'convert');
    expect((await first).status()).toBe(201);
    await expect(dialog.locator('[data-processing-status]')).toHaveText('Imported 2 presets.');

    let dropped = 0;
    await page.route(`**${IMPORT_PATH}`, async (route) => {
      if (route.request().method() !== 'POST' || dropped > 0) return route.fallback();
      dropped += 1;
      // The server commits; the browser never sees the answer.
      await route.fetch();
      return route.abort('connectionreset');
    });
    await chooseBundle(dialog, 'convert');
    const panel = dialog.locator('[data-processing-preset-import-recovery]');
    await expect(panel).toBeVisible();
    expect(dropped).toBe(1);
    await page.unroute(`**${IMPORT_PATH}`);
    let imports = 0;
    page.on('request', (request) => {
      if (request.method() === 'POST' && new URL(request.url()).pathname === IMPORT_PATH) imports += 1;
    });

    await panel.getByRole('button', { name: 'Check result' }).click();
    await expect(dialog.locator('[data-processing-status]'))
      .toHaveText('Imported 2 presets. 2 renamed to avoid name conflicts.');
    await expect(panel).toBeHidden();
    await expect.poll(() => listedNames(dialog)).toEqual(expect.arrayContaining(['Imported One (1)', 'Imported Two (1)']));
    expect(imports).toBe(0);
    expect(fixture.presets()).toHaveLength(4);
    expect(fixture.batches()).toEqual([
      { operation_type: 'convert', imported_count: 2, renamed_count: 0 },
      { operation_type: 'convert', imported_count: 2, renamed_count: 2 },
    ]);
  } finally {
    await fixture.close();
  }
});
