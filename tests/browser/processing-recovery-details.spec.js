import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { build } from 'vite';
import { createApp } from '../helpers/app.js';
import { createAssetManifest } from '../../src/asset-manifest.js';
import { installationAuthentication } from '../helpers/native-authentication-double.js';
import { closeDatabase } from '../../src/db.js';
import { createProcessingRecoveryGateRepository } from '../../src/data/processing-recovery-gate-repository.js';
import { openTestDatabase } from '../helpers/database.js';

const DATABASE = 'ef'.repeat(16);
const RESTRICTED = '11'.repeat(16);
const HISTORY = '22'.repeat(16);
const LONG_PATH = `final/${'a-rather-long-file-name-'.repeat(6)}.png`;

let buildRoot;
let viteDistRoot;
let assetManifest;

test.beforeAll(async () => {
  buildRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-recovery-details-build-'));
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

const entry = (id, extra) => ({
  operation_id: id, label: 'legacy-watermark', origin: 'legacy', phase: 'attention', outcome: null, since: '2026-10-01T10:00:00.000Z',
  created_at: 1_764_000_000_000, updated_at: 1_764_000_000_000, other_generation: false, standing: 'active',
  storage: { state: 'not_observed' }, conditions: [], actions: ['check_again'], items: [], continued: false, complete: true, ...extra,
});
const settledJob = (result) => ({ jobId: 3, state: 'succeeded', refused: false, result, failure: null });

// The application over a stand-in for the native recovery client whose
// records the test holds; the real worker's are in tests/native-qualification.
async function createFixture(page, records) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-recovery-details-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openTestDatabase(path.join(root, 'test.db'));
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
    const state = { restricted: false, entries: [], ...records };
    const recovery = {
      database: DATABASE,
      processingRestricted: async () => state.restricted,
      view: async () => ({ processing_restricted: state.restricted, entries: state.entries, next: null }),
      reconcile: async (_projectId, operationId) => {
        state.restricted = false;
        state.entries = state.entries.filter((candidate) => candidate.operation_id !== operationId);
        return {
          request: settledJob({ status: 'reconciliation' }), scan: { project: 'complete', coverage: [] },
          settlement: settledJob({ status: 'settled', released: 1, requested: 1, outcome: 'legacy_accepted' }),
        };
      },
      acknowledge: async (_projectId, operationId) => {
        state.entries = state.entries.filter((candidate) => candidate.operation_id !== operationId);
        return settledJob({ status: 'acknowledged' });
      },
    };
    const authentication = installationAuthentication(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot, assetManifest, useViteAssets: true, viteDistRoot, authentication,
      nativeRecoveryComposition: {
        pendingPaths: {
          heldBy: () => () => false, conflicts: () => [], reconciliationExemption: () => null, generation: () => 'g', atomically: (write) => write(),
        },
        createRecovery: () => recovery,
      },
    });
    const project = app.locals.projectService.create({ title: 'Recovery Details Browser', status: 'tbd' });
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const baseURL = `http://127.0.0.1:${server.address().port}`;
    const posts = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.origin === baseURL && request.method() === 'POST') posts.push({ path: url.pathname, body: request.postDataJSON() });
    });
    return { app, db, project, state, baseURL, posts, close, repository: app.locals.processingRecoveryEvidenceRepository };
  } catch (error) {
    await close();
    throw error;
  }
}

const openAssets = (page, fixture) => page.goto(`${fixture.baseURL}/projects/${fixture.project.id}/assets?view=list`);
const variant = (page, name) => page.locator(`.processing-recovery-entry-point--page [data-recovery-entry-variant="${name}"]`);
const recoveryDialog = (page) => page.locator('#processing-recovery-details-dialog');

function leaveUnadopted(fixture) {
  const group = fixture.repository.createMutationGroup({
    projectId: fixture.project.id, operation: 'convert', runId: 'run', itemKey: 'final/source.png',
  });
  fixture.repository.createEvidence({
    projectId: fixture.project.id, mutationGroupId: group.groupId, artifactRole: 'stage-output', retentionReason: 'residue',
    artifactPath: '.creatorcrate-convert-staging/0123456789abcdef.0.output', lifecycle: 'dispensable',
  });
  createProcessingRecoveryGateRepository(fixture.db).markRecoveryRequired(fixture.project.id);
}

test('earlier records recovery has not taken over are reported, with no action on them', async ({ page }) => {
  const fixture = await createFixture(page);
  try {
    leaveUnadopted(fixture);
    await openAssets(page, fixture);
    await expect(variant(page, 'unadopted')).toBeVisible();
    await expect(variant(page, 'gated')).toBeHidden();
    await expect(variant(page, 'evidence')).toBeHidden();
    await variant(page, 'unadopted').getByRole('button', { name: 'Recovery Details' }).click();
    const dialog = recoveryDialog(page);
    const notice = dialog.locator('[data-recovery-details-unadopted]');
    await expect(notice).toContainText('2 earlier recovery records (1 recorded file) have not been taken over by recovery.');
    await expect(notice).toContainText('Processing of this project stays closed while they remain.');
    await expect(dialog.locator('[data-recovery-details-summary]')).not.toContainText('Nothing needs attention');
    await expect(dialog.getByRole('button')).toHaveCount(2);
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    expect(fixture.posts).toEqual([]);
  } finally {
    await fixture.close();
  }
});

test('accepting the current files lifts the restriction, and acknowledging the rest hides the entry point', async ({ page }) => {
  const fixture = await createFixture(page, {
    restricted: true,
    entries: [
      entry(RESTRICTED, { conditions: ['acceptance_required'], actions: ['check_again', 'accept_current_files'] }),
      entry(HISTORY, { standing: 'settled_automatically', phase: 'settled', outcome: 'legacy_resolved', actions: ['acknowledge'] }),
    ],
  });
  try {
    await openAssets(page, fixture);
    await expect(variant(page, 'gated')).toBeVisible();
    await variant(page, 'gated').getByRole('button', { name: 'Recovery Details' }).click();
    const dialog = recoveryDialog(page);
    await dialog.getByRole('button', { name: 'Accept current files' }).click();
    await page.getByRole('alertdialog').or(page.locator('dialog[open]').last()).getByRole('button', { name: 'Accept current files' }).last().click();
    await expect(dialog.locator('[data-recovery-details-status]')).toContainText('no longer restricts processing');
    await expect(dialog.locator(`[data-recovery-entry="${RESTRICTED}"]`)).toHaveCount(0);
    await expect(variant(page, 'gated')).toBeHidden();
    await dialog.getByRole('button', { name: 'Acknowledge' }).click();
    await expect(dialog.locator('[data-recovery-details-summary]')).toContainText('Nothing needs attention');
    await expect(variant(page, 'evidence')).toBeHidden();
    expect(fixture.posts.map((post) => post.body)).toEqual([
      { database: DATABASE, operationId: RESTRICTED, acceptCurrentFiles: true }, { database: DATABASE, operationId: HISTORY },
    ]);
  } finally {
    await fixture.close();
  }
});

test('Recovery Details fits a 360px viewport', async ({ page }) => {
  const fixture = await createFixture(page, {
    entries: [entry(RESTRICTED, {
      items: [{
        ordinal: 0, effect: 'capture', path: LONG_PATH, source_path: null, stage: '0123456789abcdef.0.original', state: 'not_applied', pending: true,
        staged: true, role: 'original', critical: true, awaiting_scan: true, restorable: true, disposable: true, conditions: [],
      }],
    })],
  });
  try {
    leaveUnadopted(fixture);
    await page.setViewportSize({ width: 360, height: 740 });
    await openAssets(page, fixture);
    await variant(page, 'unadopted').getByRole('button', { name: 'Recovery Details' }).click();
    const dialog = recoveryDialog(page);
    await expect(dialog.locator('[data-recovery-entry]')).toHaveCount(1);

    const layout = await dialog.evaluate((element) => {
      const card = element.querySelector('.app-dialog-card');
      const rect = element.getBoundingClientRect();
      const close = element.querySelector('[data-dialog-close]').getBoundingClientRect();
      const overflowing = Array.from(element.querySelectorAll('.processing-recovery-entry, .processing-recovery-path, .processing-recovery-entry-actions'))
        .filter((node) => node.scrollWidth > node.clientWidth + 1).length;
      return {
        left: rect.left, right: rect.right, viewport: window.innerWidth,
        cardScroll: card.scrollWidth, cardClient: card.clientWidth,
        closeVisible: close.left >= 0 && close.right <= window.innerWidth && close.top >= 0,
        overflowing,
        pageScroll: document.documentElement.scrollWidth,
      };
    });
    expect(layout.left).toBeGreaterThanOrEqual(0);
    expect(layout.right).toBeLessThanOrEqual(layout.viewport);
    expect(layout.cardScroll).toBeLessThanOrEqual(layout.cardClient);
    expect(layout.overflowing).toBe(0);
    expect(layout.closeVisible).toBe(true);
    expect(layout.pageScroll).toBeLessThanOrEqual(360);
    await page.screenshot({ path: test.info().outputPath('recovery-details-360.png') });
  } finally {
    await fixture.close();
  }
});

test('an archived project keeps read-only Recovery Details', async ({ page }) => {
  const fixture = await createFixture(page, { restricted: true, entries: [entry(RESTRICTED, { conditions: ['acceptance_required'], actions: ['check_again'] })] });
  try {
    fixture.app.locals.projectService.archive(fixture.project.id);
    await openAssets(page, fixture);
    await expect(variant(page, 'gated')).toContainText('This archived project is read-only.');
    await variant(page, 'gated').getByRole('button', { name: 'Recovery Details' }).click();
    const dialog = recoveryDialog(page);
    await expect(dialog).toContainText('its files are only checked, never changed');
    await expect(dialog.getByRole('button', { name: 'Accept current files' })).toHaveCount(0);
    expect(fixture.posts).toEqual([]);
  } finally {
    await fixture.close();
  }
});
