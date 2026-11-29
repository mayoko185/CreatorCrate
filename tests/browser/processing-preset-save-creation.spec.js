// ID-07.2e — Save as preset in the real Convert, Workflow Prompt and
// Watermark dialogs runs through the shared creation controller: a keyed
// JSON request, the new preset selected on success, a lost response kept on
// the recovery panel and replayed (never duplicated or reported as a name
// conflict), and a genuine name conflict reported on the kept draft.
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
const DIALOGS = Object.freeze({
  convert: 'processing-convert-dialog',
  'workflow-prompt': 'processing-workflow-dialog',
  watermark: 'processing-watermark-dialog',
});

let buildRoot;
let viteDistRoot;
let assetManifest;

test.beforeAll(async () => {
  buildRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072e-browser-build-'));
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
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072e-browser-'));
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
    const project = app.locals.projectService.create({ title: 'Preset Save Creation', status: 'tbd' });
    await sharp({ create: { width: 12, height: 12, channels: 4, background: '#336699' } })
      .png().toFile(path.join(projectsRoot, project.project_dir, 'final', 'source.png'));
    app.locals.assetScanner.scanProjectAssets(project.id);
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const baseURL = `http://127.0.0.1:${server.address().port}`;
    await page.goto(`${baseURL}/projects/${project.id}/assets?view=list`, { waitUntil: 'domcontentloaded' });
    await page.locator('.asset-select-checkbox').first().setChecked(true);
    return {
      db,
      presets: () => db.prepare(`
        SELECT id, operation_type, display_name FROM processing_presets WHERE system_key IS NULL ORDER BY id
      `).all(),
      identities: () => db.prepare('SELECT preset_id, operation_id FROM processing_preset_creation_operations ORDER BY preset_id').all(),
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
  if (operationType === 'workflow-prompt') {
    // A Workflow preset needs complete rules; fill the dialog's starter row.
    const text = dialog.locator('[data-processing-rules="positive"] [data-processing-rule-row] textarea, [data-processing-rules="positive"] [data-processing-rule-row] input[type="text"]').first();
    await text.fill('masterwork, ');
  }
  if (operationType === 'watermark') {
    // The existing Watermark rule requires an output category.
    await dialog.locator('[data-processing-field="outputCategorySlug"]').evaluate((select) => {
      const option = [...select.options].find((candidate) => candidate.value);
      select.value = option.value;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  }
  return dialog;
}

function presetSaveResponse(page) {
  return page.waitForResponse((response) => response.request().method() === 'POST'
    && new URL(response.url()).pathname === '/processing/presets');
}

async function startSave(dialog, name) {
  await dialog.locator('[data-processing-preset-save]').click();
  const form = dialog.locator('[data-processing-preset-name-form]');
  await expect(form).toBeVisible();
  await form.locator('[data-processing-preset-name-input]').fill(name);
  return form;
}

async function expectSelected(dialog, name) {
  const select = dialog.locator('[data-processing-preset-select]');
  await expect.poll(() => select.evaluate((el) => el.selectedOptions[0]?.textContent || '')).toBe(name);
}

test('Save as preset is keyed in all three processing dialogs and selects the new preset', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    for (const operationType of Object.keys(DIALOGS)) {
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.locator('.asset-select-checkbox').first().setChecked(true);
      const dialog = await openDialog(page, operationType);
      const form = await startSave(dialog, `  Saved ${operationType}  `);
      const answered = presetSaveResponse(page);
      await form.locator('[data-processing-preset-name-submit]').click();
      const response = await answered;
      const request = response.request();
      expect(request.headers()['idempotency-key'], operationType).toBeTruthy();
      expect(JSON.parse(request.postData())).toMatchObject({ operationType, displayName: `Saved ${operationType}` });
      expect(response.status(), `${operationType} ${await response.text()}`).toBe(201);
      await expect(form).toBeHidden();
      await expectSelected(dialog, `Saved ${operationType}`);
      await expect(dialog.locator('[data-processing-status]')).toHaveText('Preset saved.');
      await expect(dialog.locator('[data-processing-preset-modified]')).toBeHidden();
      await expect(dialog.locator('[data-processing-preset-update]')).toBeEnabled();
    }
    const presets = fixture.presets();
    expect(presets.map((preset) => [preset.operation_type, preset.display_name])).toEqual([
      ['convert', 'Saved convert'], ['workflow-prompt', 'Saved workflow-prompt'], ['watermark', 'Saved watermark'],
    ]);
    expect(fixture.identities().map((row) => row.preset_id)).toEqual(presets.map((preset) => preset.id));
  } finally {
    await fixture.close();
  }
});

test('a lost Save as preset response is recovered on the panel and replayed, never duplicated', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    let dropped = 0;
    await page.route('**/processing/presets', async (route) => {
      if (route.request().method() !== 'POST' || dropped > 0) return route.fallback();
      dropped += 1;
      // The server commits; the browser never sees the answer.
      await route.fetch();
      return route.abort('connectionreset');
    });
    const form = await startSave(dialog, 'Lost Answer');
    await form.locator('[data-processing-preset-name-submit]').click();
    const panel = form.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    expect(dropped).toBe(1);
    expect(fixture.presets()).toHaveLength(1);
    await expect(form.locator('[data-processing-preset-name-input]')).toHaveValue('Lost Answer');
    await expect(dialog.locator('[data-processing-error]')).toBeHidden();

    const retried = presetSaveResponse(page);
    await panel.locator('[data-creation-action="retry"]').click();
    const response = await retried;
    expect(response.status()).toBe(200);
    expect(response.headers()['idempotency-replayed']).toBe('true');
    await expect(form).toBeHidden();
    await expectSelected(dialog, 'Lost Answer');
    await expect(dialog.locator('[data-processing-status]')).toHaveText('Preset saved.');
    expect(fixture.presets()).toEqual([{ id: expect.any(Number), operation_type: 'convert', display_name: 'Lost Answer' }]);
    expect(fixture.identities()).toHaveLength(1);
  } finally {
    await fixture.close();
  }
});

test('a genuine name conflict keeps the draft and reports the existing message', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    const form = await startSave(dialog, 'webp 85 — move originals');
    const answered = presetSaveResponse(page);
    await form.locator('[data-processing-preset-name-submit]').click();
    expect((await answered).status()).toBe(422);
    await expect(dialog.locator('[data-processing-error-text]'))
      .toHaveText('A preset with that operation type and display name already exists.');
    await expect(form).toBeVisible();
    await expect(form.locator('[data-processing-preset-name-input]')).toHaveValue('webp 85 — move originals');
    expect(fixture.presets()).toEqual([]);

    // A corrected name is a new Save with a fresh key.
    await form.locator('[data-processing-preset-name-input]').fill('Distinct');
    const second = presetSaveResponse(page);
    await form.locator('[data-processing-preset-name-submit]').click();
    const response = await second;
    expect(response.status()).toBe(201);
    await expectSelected(dialog, 'Distinct');
    expect(fixture.presets()).toEqual([{ id: expect.any(Number), operation_type: 'convert', display_name: 'Distinct' }]);
  } finally {
    await fixture.close();
  }
});

// ID-07-F1b — an unresolved Save as preset survives close/reopen, and Check
// result settles from the committed result the status answer carries.
async function dropNextSave(page) {
  let dropped = 0;
  await page.route('**/processing/presets', async (route) => {
    if (route.request().method() !== 'POST' || dropped > 0) return route.fallback();
    dropped += 1;
    // The server commits; the browser never sees the answer.
    await route.fetch();
    return route.abort('connectionreset');
  });
  return () => dropped;
}

function countSaveRequests(page) {
  let saves = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/processing/presets') saves += 1;
  });
  return () => saves;
}

async function reopenDialog(page, dialog, operationType) {
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await page.locator(`[data-dialog-open="${DIALOGS[operationType]}"]:visible`).first().click();
  await expect(dialog).toBeVisible();
}

// One edited setting per dialog (Workflow's starter rule is filled by openDialog).
const EDITED_SETTING = Object.freeze({ convert: ['quality', '73'], watermark: ['opacity', '0.42'] });

function settingLocator(dialog, operationType) {
  return operationType === 'workflow-prompt'
    ? dialog.locator('[data-processing-rules="positive"] [data-processing-rule-row] textarea, [data-processing-rules="positive"] [data-processing-rule-row] input[type="text"]').first()
    : dialog.locator(`[data-processing-field="${EDITED_SETTING[operationType][0]}"]`);
}

test('an unresolved Save as preset keeps its name, settings and recovery panel across close and reopen', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    for (const operationType of Object.keys(DIALOGS)) {
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.locator('.asset-select-checkbox').first().setChecked(true);
      const dialog = await openDialog(page, operationType);
      const setting = settingLocator(dialog, operationType);
      if (EDITED_SETTING[operationType]) await setting.fill(EDITED_SETTING[operationType][1]);
      const settingValue = await setting.inputValue();
      const dropped = await dropNextSave(page);
      const name = `Held ${operationType}`;
      const form = await startSave(dialog, name);
      await form.locator('[data-processing-preset-name-submit]').click();
      const panel = form.locator('[data-creation-recovery]');
      await expect(panel).toBeVisible();
      expect(dropped(), operationType).toBe(1);
      await page.unroute('**/processing/presets');

      await reopenDialog(page, dialog, operationType);
      await expect(form, operationType).toBeVisible();
      await expect(form.locator('[data-processing-preset-name-input]')).toHaveValue(name);
      await expect(setting).toHaveValue(settingValue);
      await expect(panel).toBeVisible();
      const check = panel.getByRole('button', { name: 'Check result' });
      await expect(check).toBeEnabled();

      // The kept draft is exactly the submitted one: Check result completes it.
      await check.click();
      await expect(form).toBeHidden();
      await expectSelected(dialog, name);
      await expect(dialog.locator('[data-processing-status]')).toHaveText('Preset saved.');
    }
    expect(fixture.presets().map((preset) => [preset.operation_type, preset.display_name])).toEqual([
      ['convert', 'Held convert'], ['workflow-prompt', 'Held workflow-prompt'], ['watermark', 'Held watermark'],
    ]);
    expect(fixture.identities()).toHaveLength(3);
  } finally {
    await fixture.close();
  }
});

test('an unresolved Workflow Prompt save with an empty Negative group reopens unchanged and Check result selects it', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'workflow-prompt');
    const negativeRows = dialog.locator('[data-processing-rules="negative"] [data-processing-rule-row]');
    const positiveRows = dialog.locator('[data-processing-rules="positive"] [data-processing-rule-row]');
    await negativeRows.first().locator('[data-processing-remove-rule]').click();
    await expect(negativeRows).toHaveCount(0);
    const positiveCount = await positiveRows.count();
    const dropped = await dropNextSave(page);
    const form = await startSave(dialog, 'Positive Only');
    await form.locator('[data-processing-preset-name-submit]').click();
    const panel = form.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    expect(dropped()).toBe(1);
    await page.unroute('**/processing/presets');
    const saves = countSaveRequests(page);

    await reopenDialog(page, dialog, 'workflow-prompt');
    await expect(form).toBeVisible();
    await expect(negativeRows).toHaveCount(0);
    await expect(positiveRows).toHaveCount(positiveCount);
    await expect(settingLocator(dialog, 'workflow-prompt')).toHaveValue('masterwork, ');

    await panel.getByRole('button', { name: 'Check result' }).click();
    await expect(form).toBeHidden();
    await expectSelected(dialog, 'Positive Only');
    await expect(dialog.locator('[data-processing-status]')).toHaveText('Preset saved.');
    expect(saves()).toBe(0);
    expect(fixture.presets()).toEqual([{ id: expect.any(Number), operation_type: 'workflow-prompt', display_name: 'Positive Only' }]);

    // Once settled, a fresh reopen initializes the dialog as before.
    await reopenDialog(page, dialog, 'workflow-prompt');
    await expect(negativeRows).toHaveCount(1);
    await expect(positiveRows).toHaveCount(1);
  } finally {
    await fixture.close();
  }
});

test('without an unresolved Save as preset, reopening resets the dialog as before', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    const quality = settingLocator(dialog, 'convert');
    const initial = await quality.inputValue();
    await quality.fill('73');
    const form = await startSave(dialog, 'Never Sent');
    await reopenDialog(page, dialog, 'convert');
    await expect(form).toBeHidden();
    await expect(form.locator('[data-processing-preset-name-input]')).toHaveValue('');
    await expect(form.locator('[data-creation-recovery]')).toBeHidden();
    await expect(quality).toHaveValue(initial);
    expect(fixture.presets()).toEqual([]);
  } finally {
    await fixture.close();
  }
});

test('Check result after a lost Save as preset response selects the created preset without saving again', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    const dropped = await dropNextSave(page);
    const form = await startSave(dialog, 'Checked Answer');
    await form.locator('[data-processing-preset-name-submit]').click();
    const panel = form.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    expect(dropped()).toBe(1);
    const saves = countSaveRequests(page);

    await panel.getByRole('button', { name: 'Check result' }).click();
    await expect(form).toBeHidden();
    await expectSelected(dialog, 'Checked Answer');
    await expect(dialog.locator('[data-processing-status]')).toHaveText('Preset saved.');
    await expect(dialog.locator('[data-processing-preset-update]')).toBeEnabled();
    expect(saves()).toBe(0);
    expect(fixture.presets()).toEqual([{ id: expect.any(Number), operation_type: 'convert', display_name: 'Checked Answer' }]);
    expect(fixture.identities()).toHaveLength(1);
  } finally {
    await fixture.close();
  }
});

test('Check result for a lost Save whose preset was since deleted reports the deleted result', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    const dialog = await openDialog(page, 'convert');
    await dropNextSave(page);
    const form = await startSave(dialog, 'Deleted Later');
    await form.locator('[data-processing-preset-name-submit]').click();
    const panel = form.locator('[data-creation-recovery]');
    await expect(panel).toBeVisible();
    fixture.db.prepare('DELETE FROM processing_presets WHERE display_name = ?').run('Deleted Later');
    const saves = countSaveRequests(page);

    await panel.getByRole('button', { name: 'Check result' }).click();
    await expect(panel).toContainText('The original submission created a record that has since been deleted. Nothing new was created.');
    await expect(dialog.locator('[data-processing-preset-select]')).toHaveValue('');
    await expect(dialog.locator('[data-processing-status]')).not.toHaveText('Preset saved.');
    expect(saves()).toBe(0);
    expect(fixture.presets()).toEqual([]);
  } finally {
    await fixture.close();
  }
});
