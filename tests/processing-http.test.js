import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import request from 'supertest';
import { describe, expect, it, vi } from 'vitest';
import http from 'node:http';
import {
  REPORT_PAGE_RESPONSE_BYTES, REPORT_READERS, RESPONSE_BYTES, RESPONSE_METADATA_BYTES, createProcessingRouter,
  createResponseLedger, jsonBound, statusResponseBytes,
} from '../src/routes/processing.js';
import { AssetActionError } from '../src/native/asset-action-client.js';
import { createAssetProcessingPlanner } from '../src/services/asset-processing-planner.js';
import { createAssetRenamePlanner } from '../src/services/asset-rename-planner.js';
import { AssetProcessingError } from '../src/services/asset-processing-contracts.js';
import { jobMakersOver, processingClientDouble } from './helpers/processing-client-double.js';
import { loggerOver } from './helpers/application-logs.js';
import { closeDatabase } from '../src/db.js';
import { createWatermarkDefaultService } from '../src/services/watermark-default-service.js';
import {
  WatermarkScaleMapServiceError,
} from '../src/services/watermark-scale-map-service.js';
import { createProjectOwnershipMarker, generateProjectOwnershipToken } from './helpers/project-records.js';
import { ProjectOwnershipError } from '../src/services/project-directory-ownership.js';
import { NativeProcessingError } from '../src/native/processing-client.js';
import { openTestDatabase } from './helpers/database.js';
import { processingConfigurationOf } from './helpers/processing-configuration.js';

const settle = () => new Promise((resolve) => { setImmediate(resolve); });

function createRealPlannerForAsset(relativePath) {
  const projectsRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-processing-http-'));
  const projectDirectory = '000001-project';
  fs.mkdirSync(path.join(projectsRoot, projectDirectory));
  // Planning verifies ownership: give the fake project a bound marker.
  const ownershipToken = generateProjectOwnershipToken();
  createProjectOwnershipMarker(path.join(projectsRoot, projectDirectory), ownershipToken);
  const assets = (Array.isArray(relativePath) ? relativePath : [relativePath]).map((value, index) => ({
    id: 9 + index, project_id: 1, relative_path: value, is_present: 1,
  }));
  const assetProcessingPlanner = createAssetProcessingPlanner({
    projectDirectoryOwnershipRepository: {
      findByProjectId: (projectId) => ({ projectId, token: ownershipToken, state: 'bound' }),
    },
    scopeService: {
      resolveAssetProcessingScope: (_projectId, scope) => ({
        projectId: 1,
        scope,
        assetIds: assets.map((asset) => asset.id),
        assets,
        project: { id: 1, status: 'active', archived_at: null, project_dir: projectDirectory },
        categories: [],
      }),
    },
    reads: { processingDestinations: async () => ({ assets: new Map(), artifacts: new Map(), published: new Set() }) },
    projectsRoot,
  });
  return {
    assetProcessingPlanner,
    projectDir: path.join(projectsRoot, projectDirectory),
    cleanup: () => fs.rmSync(projectsRoot, { recursive: true, force: true }),
  };
}

function createHarness(overrides = {}) {
  const project = { id: 1, status: 'active', archived_at: null };
  const processingClient = overrides.processingClient || processingClientDouble({ applicationLogger: overrides.applicationLogger });
  const convertAssets = vi.fn(async () => ({ changedCount: 1 }));
  const editWorkflowPrompts = vi.fn(async () => ({ changedCount: 1 }));
  const watermarkAssets = vi.fn(async () => ({ changedCount: 1 }));
  const createArchives = vi.fn(async () => ({ changedCount: 2 }));
  const renameAssets = vi.fn(async () => ({ requestedCount: 1, changedCount: 1 }));
  // What the jobs do, by operation, where a test's client runs them.
  const work = { convertAssets, editWorkflowPrompts, watermarkAssets, createArchives, renameAssets };
  const services = {
    work,
    projectService: { find: vi.fn(async (id) => (id === 1 ? project : null)) },
    assetReads: {
      category: vi.fn(async () => ({ rows: [{ id: 4, is_present: 1 }, { id: 5, is_present: 0 }] })),
    },
    assetProcessingScopeService: {
      resolveAssetProcessingScope: vi.fn((projectId, scope) => ({
        projectId,
        scope,
        assetIds: scope.assetIds || [9],
      })),
    },
    assetProcessingPlanner: {
      planConvert: vi.fn(async (_id, scope, options) => ({ scope, options, assetIds: scope.assetIds || [9], items: [] })),
      planWorkflowPromptEdit: vi.fn(async (_id, scope, options) => ({ scope, options, assetIds: scope.assetIds || [9], items: [] })),
      planWatermark: vi.fn(async (_id, scope, options) => ({ scope, options, assetIds: scope.assetIds || [9], items: [] })),
      renderWatermarkPreview: vi.fn(async () => ({
        buffer: Buffer.from('preview-bytes'), contentType: 'image/png', filename: 'source.png', eligibleCount: 2, variant: 'resized',
      })),
      planArchives: vi.fn(async (_id, scope, options) => ({ scope, options, assetIds: scope.assetIds || [9], items: [], archives: [{ status: 'ready' }] })),
    },
    assetProcessingService: jobMakersOver(work),
    assetRenamePlanner: {
      planRename: vi.fn(async (_id, scope, options) => ({ scope, options, assetIds: scope.assetIds || [9], items: [] })),
    },
    assetRenameJob: vi.fn((projectId, assetIds, options) => ({
      kind: 'asset_change',
      grant: 'asset-change',
      plan: vi.fn(async () => ({ specification: '{}', paths: assetIds.length })),
      present: (retained) => retained,
      failure: () => null,
      run: (updateProgress) => work.renameAssets(projectId, assetIds, options, updateProgress),
    })),
    watermarkService: {
      listWatermarks: vi.fn(() => [{ id: 10, filename: 'mark.png', relativePath: 'mark.png', width: 1, height: 1 }]),
      scanWatermarks: vi.fn(async () => ({ added: 1, updated: 0, restored: 0, removed: 0, total: 1 })),
      resolveForProcessing: vi.fn(() => ({ watermark: { id: 10 }, filePath: 'C:/not-used.png' })),
    },
    watermarkDefaultService: {
      getDefaultWatermarkId: vi.fn(() => null),
      setDefaultWatermarkId: vi.fn(async (watermarkId) => ({ watermarkId, changed: true })),
    },
    watermarkScaleMapService: {
      getScaleMap: vi.fn(() => ({ definition: { '1024x1024': 0.37, default: 0.1 } })),
      replaceScaleMap: vi.fn(async (definition) => ({ scaleMap: { definition }, entryCount: Object.keys(definition).length, changed: true })),
    },
    processingClient,
    processingPresetService: {
      listPresets: vi.fn(() => []),
      renamePreset: vi.fn(async () => ({ preset: { id: 12, displayName: 'Renamed' }, changed: true })),
      replacePreset: vi.fn(async () => ({ preset: { id: 12, config: {} }, changed: true })),
      deletePreset: vi.fn(async () => {}),
      resolvePresetForExecution: vi.fn(() => ({ operationType: 'convert', options: { format: 'webp', quality: 85, originalHandling: 'keep' } })),
    },
    ...overrides,
  };
  const app = express();
  app.use(express.json());
  app.use(createProcessingRouter(services));
  app.use((_error, _req, res, _next) => res.status(500).json({ status: 'error', message: 'Internal server error.' }));
  return { app, services, project };
}

describe('processing HTTP routes', () => {
  it.each([
    { archives: [{ archiveFormat: 'cb7', imageFormat: 'png' }] },
    { makeCbz: true },
  ])('blocks case-insensitive converted members on Preview and Apply for %j', async (options) => {
    const real = createRealPlannerForAsset(['Final/page.png', 'Final/PAGE.webp']);
    try {
      fs.mkdirSync(path.join(real.projectDir, 'Final'));
      for (const filename of ['page.png', 'PAGE.webp']) {
        fs.writeFileSync(path.join(real.projectDir, 'Final', filename), 'source bytes; planning does not render');
      }
      const { app, services } = createHarness({ assetProcessingPlanner: real.assetProcessingPlanner });
      const submit = vi.spyOn(services.processingClient, 'submit');
      const reserve = vi.spyOn(services.processingClient, 'reserveSubmission');
      const body = { scope: { type: 'selected', assetIds: [9, 10] }, options };
      const preview = await request(app).post('/projects/1/assets/processing/archive/plan').send(body).expect(200);
      expect(preview.body.plan.operationBlockers).toContainEqual(expect.objectContaining({ code: 'ARCHIVE_ENTRY_COLLISION' }));
      expect(preview.body.plan.archives).toEqual([]);
      const apply = await request(app).post('/projects/1/assets/processing/archive/apply').send(body).expect(400);
      expect(apply.body.error.code).toBe('ARCHIVE_ENTRY_COLLISION');
      expect(submit).not.toHaveBeenCalled();
      expect(reserve).toHaveBeenCalledOnce();
      expect(services.work.createArchives).not.toHaveBeenCalled();
      expect(services.processingClient.hasActiveJobs()).toBe(false);
      expect(fs.readdirSync(path.join(real.projectDir, 'Final')).sort()).toEqual(['PAGE.webp', 'page.png']);
    } finally {
      real.cleanup();
    }
  });

  it('previews explicit archives through the real planner and revalidates them on Apply before enqueue', async () => {
    const real = createRealPlannerForAsset('source.png');
    try {
      fs.writeFileSync(path.join(real.projectDir, 'source.png'), 'source bytes; Preview does not render');
      const planArchives = vi.spyOn(real.assetProcessingPlanner, 'planArchives');
      const { app, services } = createHarness({ assetProcessingPlanner: real.assetProcessingPlanner });
      const submit = vi.spyOn(services.processingClient, 'submit');
      const reserve = vi.spyOn(services.processingClient, 'reserveSubmission');
      const body = { scope: { type: 'selected', assetIds: [9] }, options: { archives: [
        { archiveFormat: 'zip', imageFormat: 'jpeg', setName: 'First' },
        { archiveFormat: 'cb7', imageFormat: 'png', setName: 'Second' },
      ] } };
      const preview = await request(app).post('/projects/1/assets/processing/archive/plan').send(body).expect(200);
      expect(preview.body.plan).toMatchObject({ executionSupported: true, operationBlockers: [], archives: [
        { configurationIndex: 0, filename: 'First_jpg_q80.zip', format: 'zip', imageFormat: 'jpeg', quality: 80, status: 'ready' },
        { configurationIndex: 1, filename: 'Second_png.cb7', containerFormat: '7z', imageFormat: 'png', status: 'ready' },
      ] });
      const normalizedBody = { ...body, options: preview.body.plan.options };
      const apply = await request(app).post('/projects/1/assets/processing/archive/apply').send(normalizedBody).expect(202);
      expect(apply.body.jobId).toEqual(expect.any(String));
      await services.processingClient.waitForIdle();
      expect(planArchives).toHaveBeenCalledTimes(2);
      expect(reserve).toHaveBeenCalledTimes(1);
      expect(services.processingClient.hasActiveJobs()).toBe(false);
      expect(submit).toHaveBeenCalledTimes(1);
      expect(services.work.createArchives).toHaveBeenCalledTimes(1);
      expect(services.work.createArchives).toHaveBeenCalledWith(
        1, [9], preview.body.plan.options, expect.any(Function),
      );

      fs.writeFileSync(path.join(real.projectDir, 'First_jpg_q80.zip'), 'appeared after Preview');
      const conflict = await request(app).post('/projects/1/assets/processing/archive/apply').send(normalizedBody).expect(409);
      expect(conflict.body.error.code).toBe('ARCHIVE_DESTINATION_CONFLICT');
      expect(planArchives).toHaveBeenCalledTimes(3);
      expect(services.processingClient.hasActiveJobs()).toBe(false);
      expect(submit).toHaveBeenCalledTimes(1);
    } finally {
      real.cleanup();
    }
  });

  it.each([
    [{ archives: [] }, 'INVALID_ARCHIVE_ENTRIES'],
    [{ archives: [{ archiveFormat: 'rar', imageFormat: 'jpeg' }] }, 'INVALID_ARCHIVE_FORMAT'],
    [{ archives: [{ archiveFormat: 'zip', imageFormat: 'jpeg', quality: 0 }] }, 'INVALID_ARCHIVE_QUALITY'],
    [{ archives: [{ archiveFormat: 'zip', imageFormat: 'png', lossless: false }] }, 'INVALID_ARCHIVE_LOSSLESS'],
    [{ archives: [{ archiveFormat: 'zip', imageFormat: 'jpeg' }], makeArchives: true }, 'AMBIGUOUS_ARCHIVE_OPTIONS'],
    [{ archives: [0, 1].map(() => ({ archiveFormat: 'zip', imageFormat: 'jpeg' })) }, 'INTRA_BATCH_COLLISION'],
  ])('validates explicit archive requests on Preview and Apply: %j', async (options, code) => {
    const real = createRealPlannerForAsset('source.png');
    try {
      fs.writeFileSync(path.join(real.projectDir, 'source.png'), 'source bytes');
      const { app, services } = createHarness({ assetProcessingPlanner: real.assetProcessingPlanner });
      const submit = vi.spyOn(services.processingClient, 'submit');
      for (const mode of ['plan', 'apply']) {
        const response = await request(app).post(`/projects/1/assets/processing/archive/${mode}`)
          .send({ scope: { type: 'selected', assetIds: [9] }, options });
        if (mode === 'plan' && code === 'INTRA_BATCH_COLLISION') {
          expect(response.status).toBe(200);
          expect(response.body.plan.operationBlockers[0].code).toBe(code);
        } else {
          expect(response.status).toBe(400);
          expect(response.body.error.code).toBe(code);
        }
      }
      expect(submit).not.toHaveBeenCalled();
      expect(services.processingClient.hasActiveJobs()).toBe(false);
    } finally {
      real.cleanup();
    }
  });

  it.each([
    ['convert', { format: 'webp', quality: 85, originalHandling: 'keep' }],
    ['workflow-prompt', { positive: [], negative: [] }],
    ['watermark', { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 }],
    ['archive', { makeArchives: true, archiveFormat: '7z' }],
    ['rename', { renames: [{ assetId: 9, basename: 'renamed' }] }],
  ])('passes safe %s lifecycle metadata through the common job service', async (operation, options) => {
    const applicationLogger = { info: vi.fn(), warn: vi.fn(), error: vi.fn() };
    const { app } = createHarness({ applicationLogger });
    const response = await request(app)
      .post(`/projects/1/assets/processing/${operation}/apply`)
      .send({ scope: { type: 'selected', assetIds: [9] }, options })
      .expect(202);

    await settle();
    const entries = applicationLogger.info.mock.calls.map(([entry]) => entry)
      .filter((entry) => entry.correlationId === response.body.jobId);
    expect(entries).toEqual(expect.arrayContaining([
      expect.objectContaining({ event: 'processing.job.queued', projectId: 1, context: { operation, assetCount: 1 } }),
      expect.objectContaining({ event: 'processing.job.succeeded', projectId: 1, context: expect.objectContaining({ operation, assetCount: 1 }) }),
    ]));
    expect(new Set(entries.map((entry) => entry.correlationId))).toEqual(new Set([response.body.jobId]));
    expect(JSON.stringify(entries)).not.toContain('quality');
    expect(JSON.stringify(entries)).not.toContain('watermarkId');
  });

  it('plans selected custom Convert options as stable JSON without applying', async () => {
    const { app, services } = createHarness();
    const response = await request(app)
      .post('/projects/1/assets/processing/convert/plan')
      .send({
        scope: { type: 'selected', assetIds: [9] },
        options: { format: 'webp', quality: 85, originalHandling: 'keep' },
      });

    expect(response.status).toBe(200);
    expect(response.body).toMatchObject({ ok: true, operation: 'convert' });
    expect(services.assetProcessingPlanner.planConvert).toHaveBeenCalledWith(
      1,
      { type: 'selected', assetIds: [9] },
      { format: 'webp', quality: 85, originalHandling: 'keep' },
    );
    expect(services.work.convertAssets).not.toHaveBeenCalled();
  });

  it('normalizes per-asset Rename mappings and reuses the common plan/apply job path', async () => {
    const { app, services } = createHarness();
    const body = {
      scope: { type: 'selected', assetIds: [9] },
      options: { renames: [{ assetId: '9', basename: 'renamed' }] },
    };

    const planned = await request(app)
      .post('/projects/1/assets/processing/rename/plan')
      .send(body)
      .expect(200);
    expect(planned.body).toMatchObject({ ok: true, operation: 'rename' });
    expect(services.assetRenamePlanner.planRename).toHaveBeenCalledWith(
      1,
      body.scope,
      { renames: [{ assetId: 9, basename: 'renamed' }] },
    );

    const submitted = await request(app)
      .post('/projects/1/assets/processing/rename/apply')
      .send(body)
      .expect(202);
    await settle();

    expect(services.work.renameAssets).toHaveBeenCalledWith(
      1,
      [9],
      { renames: [{ assetId: 9, basename: 'renamed' }] },
      expect.any(Function),
    );
    expect(services.processingClient.peek(submitted.body.jobId)).toMatchObject({
      state: 'succeeded',
      result: {
        result: { requestedCount: 1, changedCount: 1 },
        refreshUrl: '/projects/1/assets',
      },
    });

    const nonSelected = await request(app)
      .post('/projects/1/assets/processing/rename/plan')
      .send({ scope: { type: 'project' }, options: body.options })
      .expect(400);
    expect(nonSelected.body).toMatchObject({
      ok: false,
      error: { code: 'RENAME_REQUIRES_SELECTED_SCOPE', field: 'scope.type' },
    });
  });

  it('answers 409 for a queued Rename that a protected path or other work holds up, and queues nothing', async () => {
    const body = {
      scope: { type: 'selected', assetIds: [9] },
      options: { renames: [{ assetId: 9, basename: 'renamed' }] },
    };
    const refusal = async (planRename, route) => {
      const { app, services } = createHarness();
      services.assetRenamePlanner.planRename.mockImplementation(planRename);
      const response = await request(app).post(`/projects/1/assets/processing/rename/${route}`).send(body);
      await settle();
      expect(services.work.renameAssets).not.toHaveBeenCalled();
      return response;
    };

    const pending = async () => ({
      assetIds: [9],
      items: [{ assetId: 9, status: 'error', reasonCode: 'NATIVE_PATH_PENDING', reason: 'Not settled yet.' }],
    });
    const held = await refusal(pending, 'apply');
    expect([held.status, held.body]).toEqual([409, { ok: false, error: { code: 'NATIVE_PATH_PENDING', message: 'Not settled yet.' } }]);

    const busy = createAssetRenamePlanner({
      scopeService: { resolveAssetProcessingScope: () => ({ scope: body.scope, assetIds: [9], assets: [] }) },
      inspectRenames: async () => { throw new AssetActionError('No file was changed (PROJECT_BUSY).', { code: 'PROJECT_BUSY' }); },
    });
    for (const route of ['plan', 'apply']) {
      // eslint-disable-next-line no-await-in-loop
      const refused = await refusal((...args) => busy.planRename(...args), route);
      expect([refused.status, refused.body]).toEqual([
        409, { ok: false, error: { code: 'PROJECT_BUSY', message: 'Another project operation is already in progress. Try again.' } },
      ]);
    }
  });

  it('accepts global watermarkId for plan and apply and rejects mixed identities', async () => {
    const { app, services } = createHarness();
    const options = {
      mode: 'patreon',
      outputFormat: 'png',
      deleteSource: false,
      watermarkId: 10,
    };
    const plan = await request(app)
      .post('/projects/1/assets/processing/watermark/plan')
      .send({
        scope: { type: 'selected', assetIds: [9] },
        options,
      });

    expect(plan.status).toBe(200);
    expect(services.assetProcessingPlanner.planWatermark).toHaveBeenCalledWith(
      1,
      { type: 'selected', assetIds: [9] },
      options,
    );

    const apply = await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({
        scope: { type: 'selected', assetIds: [9] },
        options,
      });

    expect(apply.status).toBe(202);
    expect(apply.body.jobId).toEqual(expect.any(String));
    await settle();
    expect(services.work.watermarkAssets).toHaveBeenCalledWith(1, [9], options, expect.any(Function));

  });

  it('renders a Watermark preview image through the trusted plan payload without applying', async () => {
    const { app, services } = createHarness();
    const options = { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 };
    const response = await request(app)
      .post('/projects/1/assets/processing/watermark/preview-image')
      .send({ scope: { type: 'selected', assetIds: [9] }, options });

    expect(response.status).toBe(200);
    expect(response.headers['content-type']).toMatch(/^image\/png/);
    expect(response.headers['x-creatorcrate-preview-source']).toBe('source.png');
    expect(response.headers['x-creatorcrate-preview-eligible-count']).toBe('2');
    expect(response.body).toEqual(Buffer.from('preview-bytes'));
    expect(services.assetProcessingPlanner.renderWatermarkPreview).toHaveBeenCalledWith(
      1, { type: 'selected', assetIds: [9] }, options,
    );
    expect(services.work.watermarkAssets).not.toHaveBeenCalled();
  });

  it('plans and applies the standalone Archive operation through explicit routes', async () => {
    const { app, services } = createHarness();
    const plan = await request(app)
      .post('/projects/1/assets/processing/archive/plan')
      .send({
        scope: { type: 'selected', assetIds: [9] },
        options: { makeArchives: true, archiveFormat: '7z' },
      });

    expect(plan.status).toBe(200);
    expect(plan.body).toMatchObject({ ok: true, operation: 'archive' });
    expect(services.assetProcessingPlanner.planArchives).toHaveBeenCalledWith(
      1,
      { type: 'selected', assetIds: [9] },
      { makeArchives: true, archiveFormat: '7z' },
    );
    expect(services.work.createArchives).not.toHaveBeenCalled();

    const apply = await request(app)
      .post('/projects/1/assets/processing/archive/apply')
      .send({
        scope: { type: 'category', categoryId: 4 },
        options: { makeCbz: true },
      });

    expect(apply.status).toBe(202);
    expect(apply.body).toMatchObject({ ok: true, operation: 'archive', jobId: expect.any(String) });
    await settle();
    expect(services.assetProcessingScopeService.resolveAssetProcessingScope).not.toHaveBeenCalled();
    expect(services.work.createArchives).toHaveBeenCalledWith(
      1,
      [4],
      { makeCbz: true },
      expect.any(Function),
    );
  });

  it('resolves a preset once and applies the resulting normalized options', async () => {
    const { app, services } = createHarness();
    const response = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'project' }, presetId: 12 });

    expect(response.status).toBe(202);
    expect(response.body).toMatchObject({ ok: true, operation: 'convert', jobId: expect.any(String) });
    await settle();
    expect(services.processingPresetService.resolvePresetForExecution).toHaveBeenCalledWith(12, {});
    expect(services.assetProcessingScopeService.resolveAssetProcessingScope).not.toHaveBeenCalled();
    expect(services.work.convertAssets).toHaveBeenCalledWith(
      1,
      [9],
      { format: 'webp', quality: 85, originalHandling: 'keep' },
      expect.any(Function),
    );
  });

  it('rejects legacy scaleMapId runtime resources before resolving a preset', async () => {
    const { app, services } = createHarness();
    const response = await request(app)
      .post('/projects/1/assets/processing/convert/plan')
      .send({ scope: { type: 'project' }, presetId: 12, runtimeResources: { scaleMapId: 999 } });

    expect(response.status).toBe(400);
    expect(response.body.error).toMatchObject({ code: 'INVALID_REQUEST', field: 'scaleMapId' });
    expect(services.processingPresetService.resolvePresetForExecution).not.toHaveBeenCalled();
  });

  it.each([
    ['plan', '/projects/1/assets/processing/watermark/plan', 'planWatermark'],
    ['apply', '/projects/1/assets/processing/watermark/apply', 'watermarkAssets'],
    ['preview-image', '/projects/1/assets/processing/watermark/preview-image', 'renderWatermarkPreview'],
  ])('rejects legacy scaleMapId in direct Watermark %s requests before execution', async (_mode, route, method) => {
    const { app, services } = createHarness();
    const response = await request(app)
      .post(route)
      .send({
        scope: { type: 'selected', assetIds: [9] },
        options: { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10, scaleMapId: 999 },
      });

    expect(response.status).toBe(400);
    expect(response.body).toEqual({
      ok: false,
      error: {
        code: 'INVALID_REQUEST',
        message: 'options contains an unsupported field: scaleMapId.',
        field: 'scaleMapId',
      },
    });
    expect(services.assetProcessingPlanner[method] ?? services.work[method]).not.toHaveBeenCalled();
  });

  it('adapts category scope to present assets in canonical repository order', async () => {
    const { app, services } = createHarness();
    const response = await request(app)
      .post('/projects/1/assets/processing/workflow-prompt/plan')
      .send({
        scope: { type: 'category', categoryId: 2 },
        options: { positive: [], negative: [] },
      });

    expect(response.status).toBe(200);
    expect(services.assetProcessingPlanner.planWorkflowPromptEdit).toHaveBeenCalledWith(
      1,
      { type: 'selected', assetIds: [4] },
      { positive: [], negative: [] },
    );
  });

  it('returns controlled JSON errors for archived projects and known conflicts', async () => {
    const { app, services, project } = createHarness();
    project.status = 'archived';
    const archived = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'project' }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } });
    expect(archived.status).toBe(409);
    expect(archived.body.error.code).toBe('PROJECT_ARCHIVED');
    const archivedArchive = await request(app)
      .post('/projects/1/assets/processing/archive/apply')
      .send({ scope: { type: 'project' }, options: { makeArchives: true } });
    expect(archivedArchive.status).toBe(409);
    expect(archivedArchive.body.error.code).toBe('PROJECT_ARCHIVED');

    project.status = 'active';
    services.watermarkScaleMapService.replaceScaleMap.mockImplementation(() => {
      throw new WatermarkScaleMapServiceError('Scale map is in use.', { code: 'SCALE_MAP_IN_USE' });
    });
    const conflict = await request(app).post('/processing/scale-map/replace').send({ definition: {} });
    expect(conflict.status).toBe(409);
    expect(conflict.body).toEqual({
      ok: false,
      error: { code: 'SCALE_MAP_IN_USE', message: 'Scale map is in use.' },
    });
  });

  it('exposes only the singleton Scale Map HTTP contract', async () => {
    const { app, services } = createHarness();
    const listed = await request(app).get('/processing/scale-map');
    expect(listed.status).toBe(200);
    expect(listed.body).toEqual({ ok: true, definition: { '1024x1024': 0.37, default: 0.1 } });

    const replaced = await request(app)
      .post('/processing/scale-map/replace')
      .send({ definition: { '1920x1080': 0.22, default: 0.1 } });
    expect(replaced.status).toBe(200);
    expect(replaced.body).toEqual({ ok: true, definition: { '1920x1080': 0.22, default: 0.1 } });
    expect(services.watermarkScaleMapService.replaceScaleMap).toHaveBeenCalledWith({ '1920x1080': 0.22, default: 0.1 });

    for (const route of [
      '/processing/scale-maps', '/processing/scale-maps/99/rename',
      '/processing/scale-maps/99/replace', '/processing/scale-maps/99/delete',
    ]) {
      await request(app).post(route).send({}).expect(404);
    }
  });

  it('rejects forbidden filesystem fields and wrong-project or malformed request input', async () => {
    const { app } = createHarness();
    const forbidden = await request(app)
      .post('/projects/1/assets/processing/watermark/plan')
      .send({
        scope: { type: 'project' },
        options: { watermarkPath: 'C:/secret.png' },
      });
    expect(forbidden.status).toBe(400);
    expect(forbidden.body.error.field).toBe('watermarkPath');

    const missing = await request(app)
      .post('/projects/99/assets/processing/convert/plan')
      .send({ scope: { type: 'project' }, options: {} });
    expect(missing.status).toBe(404);
    expect(missing.body.error.code).toBe('PROJECT_NOT_FOUND');
  });

  it('lists global Watermark candidates, scans manually, and exposes no source mutation routes', async () => {
    const { app, services } = createHarness();
    const listed = await request(app).get('/processing/watermarks');
    expect(listed.status).toBe(200);
    expect(listed.body).toEqual({
      ok: true,
      watermarks: [{ id: 10, filename: 'mark.png', relativePath: 'mark.png', width: 1, height: 1 }],
    });

    const scanned = await request(app).post('/processing/watermarks/scan').send({});
    expect(scanned.status).toBe(200);
    expect(scanned.body).toEqual({ ok: true, scan: { added: 1, updated: 0, restored: 0, removed: 0, total: 1 } });
    expect(services.watermarkService.scanWatermarks).toHaveBeenCalledOnce();

    for (const route of [
      '/processing/watermarks',
      '/processing/watermarks/10/rename',
      '/processing/watermarks/10/replace',
      '/processing/watermarks/10/delete',
    ]) {
      await request(app).post(route).send({}).expect(404);
    }
  });

  it('records one safe activity entry for each processing resource mutation', async () => {
    const applicationLogger = { info: vi.fn(), warn: vi.fn(), error: vi.fn() };
    const { app } = createHarness({
      applicationLogger,
      processingPresetService: {
        listPresets: vi.fn(() => []),
        renamePreset: vi.fn(async () => ({ preset: { id: 12, operationType: 'convert' }, changed: true })),
        replacePreset: vi.fn(async () => ({ preset: { id: 12, operationType: 'convert' }, changed: true })),
        deletePreset: vi.fn(async () => {}),
        resolvePresetForExecution: vi.fn(),
      },
    });

    await request(app).post('/processing/watermarks/scan').send({}).expect(200);
    await request(app).post('/processing/watermarks/default').send({ watermarkId: 10 }).expect(200);
    await request(app).post('/processing/scale-map/replace').send({ definition: { default: 0.1 } }).expect(200);
    // Save as preset and Import presets are keyed creations (their activity
    // is recorded at the creation delivery boundary); without a key nothing
    // is created.
    await request(app).post('/processing/presets').send({ operationType: 'convert', displayName: 'Safe', config: {} }).expect(503);
    await request(app).post('/processing/presets/import').send({ operationType: 'convert', presets: [] }).expect(503);
    await request(app).post('/processing/presets/12/rename').send({ displayName: 'Renamed' }).expect(200);
    await request(app).post('/processing/presets/12/replace').send({ config: {} }).expect(200);
    await request(app).post('/processing/presets/12/delete').send({}).expect(200);

    const entries = applicationLogger.info.mock.calls.map(([entry]) => entry);
    expect(entries.map((entry) => entry.event)).toEqual([
      'processing.watermark.scan.completed',
      'processing.watermark.default.changed',
      'processing.scale_map.updated',
      'processing.preset.renamed',
      'processing.preset.updated',
      'processing.preset.deleted',
    ]);
    expect(entries).toEqual(expect.arrayContaining([
      expect.objectContaining({ event: 'processing.watermark.scan.completed', kind: 'diagnostic', context: { added: 1, updated: 0, restored: 0, removed: 0, total: 1 } }),
    ]));
    expect(JSON.stringify(entries)).not.toMatch(/mark\.png|relativePath|config|definition/i);
  });

  it('persists a processing resource action through the real logger and application-log repository', async () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-processing-resource-log-'));
    const db = openTestDatabase(path.join(directory, 'logs.db'));
    const applicationLogger = loggerOver(db);

    try {
      const { app } = createHarness({ applicationLogger });
      await request(app).post('/processing/watermarks/scan').send({}).expect(200);

      expect(db.prepare("SELECT subsystem, event FROM application_logs WHERE event = 'processing.watermark.scan.completed'").get())
        .toEqual({ subsystem: 'processing', event: 'processing.watermark.scan.completed' });
    } finally {
      closeDatabase(db);
      fs.rmSync(directory, { recursive: true, force: true });
    }
  });

  it('persists a changed Watermark default ID once through the real logger and application-log repository', async () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-processing-log-'));
    const db = openTestDatabase(path.join(directory, 'creatorcrate.db'));
    const applicationLogger = loggerOver(db);
    const defaultWatermarkResourceService = {
      readCurrent: vi.fn((watermarkId) => ({ watermark: { id: watermarkId } })),
    };
    db.prepare("INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (17, 'w', 'w', ?, 1, 1)").run('a'.repeat(64));
    const watermarkDefaultService = createWatermarkDefaultService({
      ...processingConfigurationOf(db),
      watermarkService: defaultWatermarkResourceService,
    });

    try {
      const { app } = createHarness({ applicationLogger, watermarkDefaultService });
      await request(app).post('/processing/watermarks/default').send({ watermarkId: 17 }).expect(200);
      await request(app).post('/processing/watermarks/default').send({ watermarkId: 17 }).expect(200);

      const rows = db.prepare('SELECT subsystem, level, kind, event, context_json FROM application_logs WHERE event = ?').all('processing.watermark.default.changed');
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({
        subsystem: 'processing',
        level: 'info',
        kind: 'activity',
        event: 'processing.watermark.default.changed',
      });
      expect(JSON.parse(rows[0].context_json)).toEqual({ watermarkId: 17 });
    } finally {
      closeDatabase(db);
      fs.rmSync(directory, { recursive: true, force: true });
    }
  });

  it('accepts an apply request before execution and exposes queued, running, and succeeded status snapshots', async () => {
    const { app, services } = createHarness();
    let releaseBlocker;
    const blocker = new Promise((resolve) => { releaseBlocker = resolve; });
    await services.processingClient.submit({
      projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: () => blocker,
    });
    await settle();

    let beginProcessing;
    const processingStarted = new Promise((resolve) => { beginProcessing = resolve; });
    let releaseProcessing;
    const processingGate = new Promise((resolve) => { releaseProcessing = resolve; });
    services.work.convertAssets.mockImplementation(async (_projectId, _assetIds, _options, updateProgress) => {
      updateProgress({ completed: 0, total: 1 });
      beginProcessing();
      await processingGate;
      updateProgress({ completed: 1, total: 1 });
      return { changedCount: 3 };
    });

    const submitted = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);

    expect(submitted.body).toEqual({ ok: true, operation: 'convert', jobId: expect.any(String) });
    expect(services.work.convertAssets).not.toHaveBeenCalled();
    const queued = await request(app).get(`/processing/jobs/${submitted.body.jobId}`).expect(200);
    expect(queued.body.job).toMatchObject({ id: submitted.body.jobId, state: 'queued', progress: null, result: null, error: null });

    releaseBlocker();
    await processingStarted;
    const running = await request(app).get(`/processing/jobs/${submitted.body.jobId}`).expect(200);
    expect(running.body.job).toMatchObject({ id: submitted.body.jobId, state: 'running', progress: { completed: 0, total: 1 }, result: null, error: null });
    expect(services.work.convertAssets).toHaveBeenCalledWith(
      1,
      [9],
      { format: 'webp', quality: 85, originalHandling: 'keep' },
      expect.any(Function),
    );

    releaseProcessing();
    await settle();
    const succeeded = await request(app).get(`/processing/jobs/${submitted.body.jobId}`).expect(200);
    expect(succeeded.body.job).toEqual({
      id: submitted.body.jobId,
      state: 'succeeded',
      progress: { completed: 1, total: 1 },
      result: null,
      error: null,
      planned: { requested: 1, format: 'webp', originals: 'keep' },
      report: { state: 'published', summary: { changedCount: 3 }, detail: 'available' },
    });
  });

  describe('a project that recovery keeps closed', () => {
    const RECOVERY_REQUIRED = {
      ok: false,
      error: {
        code: 'PROCESSING_RECOVERY_REQUIRED',
        message: 'Recovery required. CreatorCrate could not confirm the state of this project\'s files. Review Recovery Details, then run Preview again before applying.',
      },
    };
    const convertBody = { scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } };
    const previewBody = {
      scope: { type: 'selected', assetIds: [9] },
      options: { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 },
    };
    const requests = ['convert', 'workflow-prompt', 'watermark', 'archive', 'rename']
      .flatMap((operation) => ['plan', 'apply'].map((mode) => `${operation}/${mode}`))
      .concat('watermark/preview-image');

    function createTwoProjectHarness(recoveryRestriction) {
      const projects = new Map([1, 2].map((id) => [id, { id, status: 'active', archived_at: null }]));
      return createHarness({ projectService: { find: vi.fn(async (id) => projects.get(id) || null) }, recoveryRestriction });
    }

    function expectNothingProcessed(services) {
      for (const method of Object.values(services.assetProcessingPlanner)) expect(method).not.toHaveBeenCalled();
      expect(services.assetRenamePlanner.planRename).not.toHaveBeenCalled();
      for (const method of Object.values(services.work)) expect(method).not.toHaveBeenCalled();
      expect(services.processingClient.hasActiveJobs()).toBe(false);
    }

    it('is refused every Preview and Apply, whatever the client supplies, while another project is not', async () => {
      const recoveryRestriction = vi.fn(async (projectId) => projectId === 1);
      const { app, services } = createTwoProjectHarness(recoveryRestriction);
      for (const requested of requests) {
        const res = await request(app)
          .post(`/projects/1/assets/processing/${requested}`)
          .send({ ...convertBody, recovered: true, previewValid: true, presetId: 1 })
          .expect(409);
        expect(res.body, requested).toEqual(RECOVERY_REQUIRED);
      }
      expect(recoveryRestriction).toHaveBeenCalledTimes(requests.length);
      expectNothingProcessed(services);

      await request(app).post('/projects/2/assets/processing/watermark/preview-image').send(previewBody).expect(200);
      await request(app).post('/projects/2/assets/processing/convert/apply').send(convertBody).expect(202);
      await services.processingClient.waitForIdle();
      expect(services.work.convertAssets).toHaveBeenCalledTimes(1);
    });

    it('processes nothing while whether recovery restricts it cannot be told', async () => {
      const { app, services } = createTwoProjectHarness(async () => { throw new Error('C:/private/creatorcrate.db'); });
      for (const requested of requests) {
        const res = await request(app).post(`/projects/1/assets/processing/${requested}`).send(convertBody).expect(503);
        expect(res.body.error.code, requested).toBe('PROCESSING_RECOVERY_UNCONFIRMED');
        expect(res.headers['retry-after']).toBe('1');
        expect(res.text).not.toContain('private');
      }
      expectNothingProcessed(services);
    });

    it('is named by the status of the job whose files could not be confirmed', async () => {
      const { app, services } = createHarness();
      services.work.convertAssets.mockRejectedValueOnce(Object.assign(new Error('C:/private/a.png'), { code: 'RECOVERY_REQUIRED' }));
      const { body } = await request(app).post('/projects/1/assets/processing/convert/apply').send(convertBody).expect(202);
      await services.processingClient.waitForIdle();
      const status = await request(app).get(`/processing/jobs/${body.jobId}`).expect(200);
      expect(status.body.job).toMatchObject({ state: 'failed', result: null, error: RECOVERY_REQUIRED.error });
    });

    it('is not one whose job a path under recovery held up, which is told where to look', async () => {
      const { app, services } = createHarness();
      services.work.convertAssets.mockRejectedValueOnce(
        Object.assign(new Error('C:/private/a.png'), { code: 'NATIVE_PATH_PENDING', nothingChanged: true }),
      );
      const { body } = await request(app).post('/projects/1/assets/processing/convert/apply').send(convertBody).expect(202);
      await services.processingClient.waitForIdle();
      const status = await request(app).get(`/processing/jobs/${body.jobId}`).expect(200);
      expect(status.body.job).toMatchObject({
        state: 'failed', result: null,
        error: {
          code: 'NATIVE_PATH_PENDING',
          message: 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.',
        },
      });
      await request(app).post('/projects/1/assets/processing/convert/apply').send(convertBody).expect(202);
      await services.processingClient.waitForIdle();
    });
  });

  it('cancels only queued jobs and prevents their processing execution', async () => {
    const { app, services } = createHarness();
    let releaseBlocker;
    const blocker = new Promise((resolve) => { releaseBlocker = resolve; });
    await services.processingClient.submit({
      projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: () => blocker,
    });
    await settle();

    const queued = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);
    const cancelled = await request(app).post(`/processing/jobs/${queued.body.jobId}/cancel`).send({}).expect(200);
    expect(cancelled.body.job).toMatchObject({ id: queued.body.jobId, state: 'cancelled' });

    releaseBlocker();
    await settle();
    expect(services.work.convertAssets).not.toHaveBeenCalled();

    let beginProcessing;
    const started = new Promise((resolve) => { beginProcessing = resolve; });
    let releaseProcessing;
    const processingGate = new Promise((resolve) => { releaseProcessing = resolve; });
    services.work.convertAssets.mockImplementation(async () => {
      beginProcessing();
      await processingGate;
      return { changedCount: 1 };
    });
    const running = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);
    await started;
    const refused = await request(app).post(`/processing/jobs/${running.body.jobId}/cancel`).send({}).expect(409);
    expect(refused.body.error).toEqual({
      code: 'PROCESSING_JOB_NOT_CANCELLABLE',
      message: 'Only queued processing jobs can be cancelled.',
    });
    releaseProcessing();
  });

  it('uses normal not-found errors for unknown jobs and validates before submission', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    const unknown = 'not-a-real-job';
    for (const response of [
      await request(app).get(`/processing/jobs/${unknown}`),
      await request(app).post(`/processing/jobs/${unknown}/cancel`).send({}),
    ]) {
      expect(response.status).toBe(404);
      expect(response.body).toEqual({
        ok: false,
        error: { code: 'PROCESSING_JOB_NOT_FOUND', message: 'Processing job not found.' },
      });
    }

    const invalid = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, runtimeResources: {} })
      .expect(400);
    expect(invalid.body.error.field).toBe('runtimeResources');
    expect(submit).not.toHaveBeenCalled();
  });

  it('rejects operation-specific invalid Apply data before it allocates a job', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    services.assetProcessingPlanner.planConvert.mockRejectedValueOnce(
      new AssetProcessingError('Quality must be an integer from 1 to 100.', { code: 'INVALID_QUALITY' }),
    );
    services.assetProcessingPlanner.planWorkflowPromptEdit.mockRejectedValueOnce(
      new AssetProcessingError('Prompt editing options are required.', { code: 'INVALID_PROMPT_OPTIONS' }),
    );

    const invalidConvert = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 999, originalHandling: 'keep' } })
      .expect(400);
    expect(invalidConvert.body).toEqual({
      ok: false,
      error: { code: 'INVALID_QUALITY', message: 'Quality must be an integer from 1 to 100.' },
    });

    const invalidWorkflow = await request(app)
      .post('/projects/1/assets/processing/workflow-prompt/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { positive: 'invalid', negative: [] } })
      .expect(400);
    expect(invalidWorkflow.body).toEqual({
      ok: false,
      error: { code: 'INVALID_PROMPT_OPTIONS', message: 'Prompt editing options are required.' },
    });

    expect(submit).not.toHaveBeenCalled();
    expect(services.assetProcessingScopeService.resolveAssetProcessingScope).not.toHaveBeenCalled();
    expect(services.work.convertAssets).not.toHaveBeenCalled();
    expect(services.work.editWorkflowPrompts).not.toHaveBeenCalled();
  });

  it('reports a planning ownership failure as a controlled 409 before it allocates a job', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    services.assetProcessingPlanner.planConvert.mockRejectedValue(new ProjectOwnershipError('MARKER_MISMATCH'));

    for (const endpoint of ['plan', 'apply']) {
      const response = await request(app)
        .post(`/projects/1/assets/processing/convert/${endpoint}`)
        .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
        .expect(409);
      expect(response.body).toEqual({
        ok: false,
        error: { code: 'MARKER_MISMATCH', message: 'Project directory belongs to a different project.' },
      });
    }
    expect(submit).not.toHaveBeenCalled();
  });

  it('rejects the real planner unsupported representation before it allocates or executes a job', async () => {
    const realPlanner = createRealPlannerForAsset('Final/readme.txt');
    try {
      const planConvert = vi.spyOn(realPlanner.assetProcessingPlanner, 'planConvert');
      const { app, services } = createHarness({ assetProcessingPlanner: realPlanner.assetProcessingPlanner });
      const submit = vi.spyOn(services.processingClient, 'submit');

      const unsupportedConvert = await request(app)
        .post('/projects/1/assets/processing/convert/apply')
        .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
        .expect(400);

      expect(unsupportedConvert.body).toEqual({
        ok: false,
        error: { code: 'UNSUPPORTED_SOURCE_TYPE', message: 'The source type is not supported by this operation.' },
      });
      expect(planConvert).toHaveBeenCalledOnce();
      expect(submit).not.toHaveBeenCalled();
      expect(services.processingClient.hasActiveJobs()).toBe(false);
      expect(services.work.convertAssets).not.toHaveBeenCalled();
      expect(services.work.editWorkflowPrompts).not.toHaveBeenCalled();
      expect(services.work.watermarkAssets).not.toHaveBeenCalled();
      expect(services.work.createArchives).not.toHaveBeenCalled();
    } finally {
      realPlanner.cleanup();
    }
  });

  it.each(['Final/clip.webm', 'Final/clip.mp4'])('rejects image-only Apply for a video-only selection (%s) before it allocates a job', async (relativePath) => {
    const realPlanner = createRealPlannerForAsset(relativePath);
    try {
      const { app, services } = createHarness({ assetProcessingPlanner: realPlanner.assetProcessingPlanner });
      const submit = vi.spyOn(services.processingClient, 'submit');

      const plan = await request(app)
        .post('/projects/1/assets/processing/convert/plan')
        .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
        .expect(200);
      expect(plan.body.plan.counts).toMatchObject({ total: 1, eligible: 0, skipped: 1 });
      expect(plan.body.plan.items[0]).toMatchObject({ status: 'skipped', operationEligibility: 'unsupported' });

      const apply = await request(app)
        .post('/projects/1/assets/processing/convert/apply')
        .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
        .expect(400);
      expect(apply.body.error.code).toBe('UNSUPPORTED_SOURCE_TYPE');
      expect(submit).not.toHaveBeenCalled();
      expect(services.work.convertAssets).not.toHaveBeenCalled();
    } finally {
      realPlanner.cleanup();
    }
  });

  it('rejects direct blocking and operation-blocker planner output before it enqueues a job', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');

    services.assetProcessingPlanner.planWorkflowPromptEdit.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: { positive: [], negative: [] },
      items: [{ status: 'blocked', reasonCode: 'NO_WORKFLOW_METADATA', reason: 'No editable workflow metadata was found.' }],
    });
    await request(app)
      .post('/projects/1/assets/processing/workflow-prompt/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { positive: [], negative: [] } })
      .expect(400);

    services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 },
      items: [{ status: 'conflict', reasonCode: 'DESTINATION_EXISTS', reason: 'The output destination already exists.' }],
    });
    await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 } })
      .expect(400);

    services.assetProcessingPlanner.planArchives.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: { makeArchives: true },
      items: [],
      archives: [{ status: 'ready' }],
      operationBlockers: [{ code: 'ARCHIVE_DESTINATION_CONFLICT', reason: 'The archive destination already exists.' }],
    });
    await request(app)
      .post('/projects/1/assets/processing/archive/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { makeArchives: true } })
      .expect(409);

    expect(submit).not.toHaveBeenCalled();
    expect(services.work.convertAssets).not.toHaveBeenCalled();
    expect(services.work.editWorkflowPrompts).not.toHaveBeenCalled();
    expect(services.work.watermarkAssets).not.toHaveBeenCalled();
    expect(services.work.createArchives).not.toHaveBeenCalled();
  });

  it('rejects non-ready watermark archive output before enqueueing while allowing valid and absent archive output', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    const watermarkOptions = { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10, makeArchives: true };

    services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: watermarkOptions,
      assetIds: [9],
      items: [],
      archives: [{ status: 'conflict', reasonCode: 'ARCHIVE_DESTINATION_CONFLICT', reason: 'The archive destination already exists.' }],
    });
    const conflict = await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: watermarkOptions })
      .expect(409);
    expect(conflict.body).toEqual({
      ok: false,
      error: { code: 'ARCHIVE_DESTINATION_CONFLICT', message: 'The archive destination already exists.' },
    });

    services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: watermarkOptions,
      assetIds: [9],
      items: [],
      archives: [],
    });
    const noArchiveOutput = await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: watermarkOptions })
      .expect(400);
    expect(noArchiveOutput.body).toEqual({
      ok: false,
      error: {
        code: 'NO_ARCHIVE_OUTPUT',
        message: 'The processing plan does not contain an archive to create.',
      },
    });

    expect(submit).not.toHaveBeenCalled();

    services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: watermarkOptions,
      assetIds: [9],
      items: [],
      archives: [{ status: 'ready' }],
    });
    const validArchive = await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: watermarkOptions })
      .expect(202);

    const noArchiveOptions = { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 };
    services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: noArchiveOptions,
      assetIds: [9],
      items: [],
      archives: [],
    });
    const noArchive = await request(app)
      .post('/projects/1/assets/processing/watermark/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: noArchiveOptions })
      .expect(202);
    await settle();

    expect(submit).toHaveBeenCalledTimes(2);
    expect(services.processingClient.peek(validArchive.body.jobId)).toMatchObject({ state: 'succeeded' });
    expect(services.processingClient.peek(noArchive.body.jobId)).toMatchObject({ state: 'succeeded' });
  });

  it('gives empty Watermark plans asset-selection precedence over archive output validation', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    const watermarkOptions = { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 };
    const emptyWatermarkCases = [
      watermarkOptions,
      { ...watermarkOptions, makeArchives: true },
      { ...watermarkOptions, makeCbz: true },
    ];

    for (const options of emptyWatermarkCases) {
      services.assetProcessingPlanner.planWatermark.mockResolvedValueOnce({
        scope: { type: 'project' },
        options,
        assetIds: [],
        items: [],
        archives: [],
      });
      const response = await request(app)
        .post('/projects/1/assets/processing/watermark/apply')
        .send({ scope: { type: 'project' }, options })
        .expect(400);
      expect(response.body).toEqual({
        ok: false,
        error: { code: 'NO_ASSETS_SELECTED', message: 'No assets selected.' },
      });
    }

    expect(submit).not.toHaveBeenCalled();
    expect(services.work.watermarkAssets).not.toHaveBeenCalled();

    services.assetProcessingPlanner.planArchives.mockResolvedValueOnce({
      scope: { type: 'project' },
      options: { makeArchives: true },
      assetIds: [],
      items: [],
      archives: [],
    });
    const standaloneArchive = await request(app)
      .post('/projects/1/assets/processing/archive/apply')
      .send({ scope: { type: 'project' }, options: { makeArchives: true } })
      .expect(400);

    expect(standaloneArchive.body).toEqual({
      ok: false,
      error: {
        code: 'NO_ARCHIVE_OUTPUT',
        message: 'The processing plan does not contain an archive to create.',
      },
    });
    expect(submit).not.toHaveBeenCalled();
    expect(services.work.createArchives).not.toHaveBeenCalled();
  });

  it('accepts informational planner items that do not block Apply', async () => {
    const { app, services } = createHarness();
    services.assetProcessingPlanner.planConvert.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: { format: 'webp', quality: 85, originalHandling: 'keep' },
      assetIds: [9],
      items: [{ status: 'skipped', operationEligibility: 'generated-output', reasonCode: 'INSIDE_OUTPUT_DIRECTORY' }],
    });

    const submitted = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);
    await settle();

    expect(services.processingClient.peek(submitted.body.jobId)).toMatchObject({ state: 'succeeded' });
    expect(services.work.convertAssets).toHaveBeenCalledOnce();
  });

  it('enqueues the planner-normalized Apply options and executes them successfully', async () => {
    const { app, services } = createHarness();
    services.assetProcessingPlanner.planConvert.mockResolvedValueOnce({
      scope: { type: 'selected', assetIds: [9] },
      options: { format: 'webp', quality: 85, originalHandling: 'keep' },
      assetIds: [9],
      items: [],
    });

    const submitted = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: '85', originalHandling: 'keep' } })
      .expect(202);
    await settle();

    expect(services.work.convertAssets).toHaveBeenCalledWith(
      1,
      [9],
      { format: 'webp', quality: 85, originalHandling: 'keep' },
      expect.any(Function),
    );
    expect(services.processingClient.peek(submitted.body.jobId)).toMatchObject({ state: 'succeeded' });
  });

  it('executes exactly the planner-resolved IDs without re-resolving a dynamic scope', async () => {
    const { app, services } = createHarness();
    let currentAssetIds = [1];
    services.assetProcessingScopeService.resolveAssetProcessingScope.mockImplementation((projectId, scope) => ({
      projectId,
      scope,
      assetIds: currentAssetIds,
    }));
    services.assetProcessingPlanner.planConvert.mockImplementation(async (projectId, scope, options) => {
      const resolved = services.assetProcessingScopeService.resolveAssetProcessingScope(projectId, scope);
      currentAssetIds = [1, 2];
      return { scope, options, assetIds: resolved.assetIds, items: [] };
    });

    const submitted = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'project' }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);
    await settle();

    expect(services.assetProcessingScopeService.resolveAssetProcessingScope).toHaveBeenCalledTimes(1);
    expect(services.assetProcessingScopeService.resolveAssetProcessingScope).toHaveBeenCalledWith(
      1,
      { type: 'directory', relativePath: '', recursive: true },
    );
    expect(services.work.convertAssets).toHaveBeenCalledWith(
      1,
      [1],
      { format: 'webp', quality: 85, originalHandling: 'keep' },
      expect.any(Function),
    );
    expect(services.work.convertAssets).not.toHaveBeenCalledWith(
      1,
      [1, 2],
      expect.anything(),
      expect.anything(),
    );
    expect(services.processingClient.peek(submitted.body.jobId)).toMatchObject({ state: 'succeeded' });
  });

  it.each([
    ['convert project scope', 'convert', 'planConvert', { type: 'project' }, { format: 'webp', quality: 85, originalHandling: 'keep' }],
    ['convert directory scope', 'convert', 'planConvert', { type: 'directory', relativePath: 'Final', recursive: true }, { format: 'webp', quality: 85, originalHandling: 'keep' }],
    ['watermark scope', 'watermark', 'planWatermark', { type: 'project' }, { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId: 10 }],
    ['workflow-prompt scope', 'workflow-prompt', 'planWorkflowPromptEdit', { type: 'project' }, { positive: [], negative: [] }],
  ])('rejects an empty concrete plan for %s before job allocation', async (_label, operation, plannerMethod, scope, options) => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    services.assetProcessingPlanner[plannerMethod].mockResolvedValueOnce({
      scope,
      options,
      assetIds: [],
      items: [],
    });

    const response = await request(app)
      .post(`/projects/1/assets/processing/${operation}/apply`)
      .send({ scope, options })
      .expect(400);

    expect(response.body).toEqual({
      ok: false,
      error: { code: 'NO_ASSETS_SELECTED', message: 'No assets selected.' },
    });
    expect(submit).not.toHaveBeenCalled();
    expect(services.work.convertAssets).not.toHaveBeenCalled();
    expect(services.work.watermarkAssets).not.toHaveBeenCalled();
    expect(services.work.editWorkflowPrompts).not.toHaveBeenCalled();
  });

  it('reports failed jobs with only the stable B2 error', async () => {
    const { app, services } = createHarness();
    services.work.convertAssets.mockImplementation(async (_projectId, _assetIds, _options, updateProgress) => {
      updateProgress({ completed: 1, total: 2 });
      throw new Error('C:/secret/staging');
    });
    const submitted = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'project' }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } })
      .expect(202);

    await settle();
    const status = await request(app).get(`/processing/jobs/${submitted.body.jobId}`).expect(200);
    expect(status.body).toEqual({
      ok: true,
      job: {
        id: submitted.body.jobId,
        state: 'failed',
        progress: { completed: 1, total: 2 },
        result: null,
        error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' },
        planned: { requested: 1, format: 'webp', originals: 'keep' },
      },
    });
  });

  it('answers that a job Core no longer retains is not found', async () => {
    const { app, services } = createHarness();
    const id = await services.processingClient.submit({ projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null });
    await services.processingClient.waitForIdle();
    await request(app).get(`/processing/jobs/${id}`).expect(200);
    services.processingClient.forget(id);
    const response = await request(app).get(`/processing/jobs/${id}`).expect(404);
    expect(response.body).toEqual({
      ok: false,
      error: { code: 'PROCESSING_JOB_NOT_FOUND', message: 'Processing job not found.' },
    });
  });

  it('reserves a deferred Apply submission during planning and releases an invalid plan without enqueueing', async () => {
    const { app, services } = createHarness();
    const submit = vi.spyOn(services.processingClient, 'submit');
    let beginPlanning;
    let releasePlanning;
    const planningStarted = new Promise((resolve) => { beginPlanning = resolve; });
    const deferredPlan = new Promise((resolve) => { releasePlanning = resolve; });
    services.assetProcessingPlanner.planConvert.mockImplementationOnce(() => {
      beginPlanning();
      return deferredPlan;
    });

    const submitted = request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } });

    const responsePromise = submitted.then((response) => response);

    await planningStarted;
    expect(services.processingClient.hasActiveJobs()).toBe(true);

    releasePlanning({
      scope: { type: 'selected', assetIds: [9] },
      options: { format: 'webp', quality: 85, originalHandling: 'keep' },
      assetIds: [],
      items: [],
    });

    const response = await responsePromise;
    expect(response.body).toEqual({
      ok: false,
      error: { code: 'NO_ASSETS_SELECTED', message: 'No assets selected.' },
    });
    expect(submit).not.toHaveBeenCalled();
    expect(services.processingClient.hasActiveJobs()).toBe(false);
    services.assetProcessingPlanner.planConvert.mockRejectedValueOnce(
      new AssetProcessingError('Planner failed.', { code: 'PLANNER_FAILED' }),
    );
    const plannerFailure = await request(app)
      .post('/projects/1/assets/processing/convert/apply')
      .send({ scope: { type: 'selected', assetIds: [9] }, options: { format: 'webp', quality: 85, originalHandling: 'keep' } });

    expect(plannerFailure.status).toBeGreaterThanOrEqual(400);
    expect(submit).not.toHaveBeenCalled();
    expect(services.processingClient.hasActiveJobs()).toBe(false);
  });
});

// What the routes hand the processing client and how they answer with it: a
// recording stand-in with its methods. The client itself is covered by
// tests/native-processing-client.test.js.
describe('processing HTTP routes and the processing client', () => {
  function nativeClient() {
    const snapshots = new Map();
    const client = {
      snapshots,
      tickets: [],
      reserveSubmission: vi.fn((projectId) => {
        const ticket = { projectId, release: vi.fn(() => true) };
        client.tickets.push(ticket);
        return ticket;
      }),
      submit: vi.fn(async () => 'native-job'),
      getJobReport: vi.fn(async () => null),
      getJob: vi.fn(async (id) => snapshots.get(id) ?? null),
      cancel: vi.fn(async () => false),
    };
    return client;
  }

  function nativeHarness() {
    const client = nativeClient();
    const nativeJob = {
      kind: 'archive_create',
      plan: vi.fn(async () => ({ specification: '{}', paths: 1 })),
      present: vi.fn((retained) => (retained ? { artifacts: retained.archives } : null)),
    };
    const archiveCreateJob = vi.fn(() => nativeJob);
    const harness = createHarness({
      processingClient: client,
      assetProcessingService: { ...jobMakersOver({}), archiveCreateJob },
    });
    return { ...harness, client, nativeJob, archiveCreateJob };
  }

  const archiveBody = { scope: { type: 'selected', assetIds: [9] }, options: { archives: [{ archiveFormat: 'zip', imageFormat: 'jpeg' }] } };

  it('submits Apply as the job its maker made, planned at execution and presented in the response envelope', async () => {
    const { app, client, nativeJob, archiveCreateJob } = nativeHarness();
    const response = await request(app).post('/projects/1/assets/processing/archive/apply').send(archiveBody).expect(202);
    expect(response.body).toEqual({ ok: true, operation: 'archive', jobId: 'native-job' });
    expect(archiveCreateJob).toHaveBeenCalledWith(1, [9], archiveBody.options);
    expect(client.submit).toHaveBeenCalledOnce();
    const [submitted] = client.submit.mock.calls[0];
    expect(submitted).toMatchObject({
      projectId: 1, operation: 'archive', assetCount: 1, kind: 'archive_create', reservation: client.tickets[0],
    });
    // Taken over by the submission: the route does not release it.
    expect(client.tickets[0].release).not.toHaveBeenCalled();

    const context = { projectId: 1, project: { id: 1 } };
    await expect(submitted.plan(context)).resolves.toEqual({ specification: '{}', paths: 1 });
    expect(nativeJob.plan).toHaveBeenCalledWith(context);
    expect(submitted.present({ archives: ['a'] })).toEqual({
      result: { artifacts: ['a'] }, refreshUrl: '/projects/1/assets',
    });
    expect(submitted.present(null)).toBeNull();
  });

  it('submits a report-bearing native job to be presented by its report alone', async () => {
    const { app, client, archiveCreateJob } = nativeHarness();
    const reported = { kind: 'archive_create', presentation: 'report', plan: vi.fn(async () => ({ specification: '{}', paths: 1 })) };
    archiveCreateJob.mockReturnValue(reported);
    await request(app).post('/projects/1/assets/processing/archive/apply').send(archiveBody).expect(202);
    const [submitted] = client.submit.mock.calls[0];
    expect(submitted).toMatchObject({ kind: 'archive_create', presentation: 'report', projectId: 1 });
    expect(submitted).not.toHaveProperty('present');
  });

  it('submits Watermark Apply as the native Watermark job and keeps its Preview offered', async () => {
    const client = nativeClient();
    const watermarkJob = { kind: 'watermark_create', presentation: 'report', plan: vi.fn() };
    const watermarkCreateJob = vi.fn(() => watermarkJob);
    const { app } = createHarness({
      processingClient: client,
      assetProcessingService: { ...jobMakersOver({}), watermarkCreateJob },
    });
    const body = { scope: { type: 'selected', assetIds: [9] }, options: { mode: 'custom', watermarkId: 4 } };
    await request(app).post('/projects/1/assets/processing/watermark/plan').send(body).expect(200);
    await request(app).post('/projects/1/assets/processing/watermark/preview-image').send(body).expect(200);
    await request(app).post('/projects/1/assets/processing/watermark/apply').send(body).expect(202);
    expect(watermarkCreateJob).toHaveBeenCalledWith(1, [9], expect.objectContaining({ mode: 'custom', watermarkId: 4 }));
    expect(client.submit.mock.calls[0][0]).toMatchObject({ operation: 'watermark', kind: 'watermark_create', presentation: 'report' });
    expect(client.submit.mock.calls[0][0]).not.toHaveProperty('present');
  });

  it('keeps Rename offered and submits its Apply as the job Core renames the files in', async () => {
    const { app, services, client } = nativeHarness();
    const body = { scope: { type: 'selected', assetIds: [9] }, options: { renames: [{ assetId: 9, basename: 'renamed' }] } };
    await request(app).post('/projects/1/assets/processing/rename/plan').send(body).expect(200);
    expect(client.submit).not.toHaveBeenCalled();
    const applied = await request(app).post('/projects/1/assets/processing/rename/apply').send(body).expect(202);
    expect(applied.body).toEqual({ ok: true, operation: 'rename', jobId: 'native-job' });
    expect(services.assetRenameJob).toHaveBeenCalledExactlyOnceWith(1, [9], body.options);
    const job = services.assetRenameJob.mock.results[0].value;
    expect(client.submit.mock.calls).toEqual([[expect.objectContaining({
      projectId: 1, operation: 'rename', assetCount: 1, reservation: client.tickets[0], kind: 'asset_change', grant: 'asset-change', failure: job.failure,
    })]]);
  });

  it('polls and cancels through the native client\'s asynchronous methods', async () => {
    const { app, client } = nativeHarness();
    const envelope = { result: { artifacts: [] }, refreshUrl: '/projects/1/assets' };
    client.snapshots.set('done', {
      id: 'done', projectId: 1, state: 'failed', progress: { completed: 1, total: 2 }, result: envelope,
      presentation: 'result', error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' },
    });
    const polled = await request(app).get('/processing/jobs/done').expect(200);
    expect(polled.body).toEqual({ ok: true, job: {
      id: 'done', state: 'failed', progress: { completed: 1, total: 2 }, result: envelope,
      error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' },
    } });
    await request(app).get('/processing/jobs/unknown').expect(404);

    client.snapshots.set('queued', { id: 'queued', state: 'queued', progress: null, result: null, error: null });
    const refused = await request(app).post('/processing/jobs/queued/cancel').expect(409);
    expect(refused.body.error.code).toBe('PROCESSING_JOB_NOT_CANCELLABLE');
    client.cancel.mockImplementation(async (id) => {
      client.snapshots.set(id, { id, state: 'cancelled', progress: null, result: null, error: null });
      return true;
    });
    const cancelled = await request(app).post('/processing/jobs/queued/cancel').expect(200);
    expect(cancelled.body.job).toMatchObject({ id: 'queued', state: 'cancelled' });
    expect(client.cancel).toHaveBeenCalledWith('queued');

    client.getJob.mockRejectedValue(new NativeProcessingError('native_unavailable', 'gone'));
    const unavailable = await request(app).get('/processing/jobs/done').expect(503);
    expect(unavailable.body.error.code).toBe('PROCESSING_UNAVAILABLE');
    expect(unavailable.headers['retry-after']).toBeUndefined();

    // Temporary overload: nothing was admitted, and the request may be asked again shortly.
    client.getJob.mockRejectedValue(new NativeProcessingError('native_busy', 'busy'));
    const busy = await request(app).get('/processing/jobs/done').expect(503);
    expect(busy.body.error.code).toBe('PROCESSING_BUSY');
    expect(busy.headers['retry-after']).toBe('1');
  });

  it('reports a submission the client refuses, and lets its reservation go', async () => {
    const { app, client } = nativeHarness();
    client.submit.mockRejectedValue(new NativeProcessingError('native_unavailable', 'gone'));
    const failed = await request(app).post('/projects/1/assets/processing/archive/apply').send(archiveBody).expect(503);
    expect(failed.body.error.code).toBe('PROCESSING_UNAVAILABLE');
    expect(client.tickets.at(-1).release).toHaveBeenCalledOnce();

    client.submit.mockRejectedValue(new NativeProcessingError('native_busy', 'busy'));
    const busy = await request(app).post('/projects/1/assets/processing/archive/apply').send(archiveBody).expect(503);
    expect([busy.body.error.code, busy.headers['retry-after']]).toEqual(['PROCESSING_BUSY', '1']);
    expect(client.tickets.at(-1).release).toHaveBeenCalledOnce();
  });

  describe('native job reports', () => {
    const PAGE = { section: 'sources', total: 1, next: null, summary: { outputs: 1 }, items: [{ ordinal: 0, asset_id: 9, path: 'a"é.png' }] };
    // As the native client returns a page: its head, and the report object's
    // JSON as the worker wrote it.
    const served = () => ({
      section: PAGE.section, total: PAGE.total, next: PAGE.next, summary: PAGE.summary, body: Buffer.from(JSON.stringify(PAGE)),
    });

    function reportHarness(getJobReport, getJob) {
      const client = nativeClient();
      client.getJobReport = vi.fn(getJobReport);
      if (getJob) client.getJob = vi.fn(getJob);
      const harness = createHarness({ processingClient: client });
      return { ...harness, client };
    }

    // A raw HTTP GET on `port` whose response is not read until `resume`
    // (backpressure), or is aborted with `abort`.
    function stalled(port, url) {
      let response;
      const req = http.get({ port, path: url, agent: false });
      const started = new Promise((resolve) => {
        req.on('response', (res) => { res.pause(); response = res; resolve(res.statusCode); });
      });
      req.on('error', () => {});
      return {
        started,
        resume: () => new Promise((resolve) => { response.on('end', resolve); response.resume(); }),
        abort: () => req.destroy(),
      };
    }

    it('reads one page of a section from a cursor, writes it as the worker encoded it, and maps every refusal', async () => {
      const { app, client } = reportHarness(async (id, { cursor }) => {
        if (id === 'unknown') return null;
        if (id === 'none') throw new NativeProcessingError('report_unavailable', 'none');
        if (id === 'gone') throw new NativeProcessingError('report_expired', 'gone');
        if (cursor?.position === 5) throw new NativeProcessingError('report_cursor', 'cursor');
        return served();
      });
      const page = await request(app).get('/processing/jobs/job-1/report?section=sources&position=0&offset=0').expect(200);
      expect(page.body).toEqual({ ok: true, report: PAGE });
      expect(page.text).toBe(`{"ok":true,"report":${JSON.stringify(PAGE)}}`);
      expect(Number(page.headers['content-length'])).toBe(Buffer.byteLength(page.text));
      expect(page.headers['cache-control']).toBe('no-store');
      expect(client.getJobReport).toHaveBeenCalledWith('job-1', { section: 'sources', cursor: { position: 0, offset: 0 } });
      await request(app).get('/processing/jobs/job-1/report?section=members').expect(200);
      expect(client.getJobReport).toHaveBeenLastCalledWith('job-1', { section: 'members', cursor: null });
      const codes = async (url, status) => (await request(app).get(url).expect(status)).body.error.code;
      expect(await codes('/processing/jobs/unknown/report?section=sources', 404)).toBe('PROCESSING_JOB_NOT_FOUND');
      expect(await codes('/processing/jobs/none/report?section=sources', 404)).toBe('PROCESSING_REPORT_NOT_FOUND');
      expect(await codes('/processing/jobs/gone/report?section=sources', 410)).toBe('PROCESSING_REPORT_EXPIRED');
      expect(await codes('/processing/jobs/job-1/report?section=sources&position=5', 400)).toBe('INVALID_REPORT_CURSOR');
      expect(await codes('/processing/jobs/job-1/report?section=everything', 400)).toBe('INVALID_REPORT_SECTION');
      expect(await codes('/processing/jobs/job-1/report?section=sources&position=-1', 400)).toBe('INVALID_REPORT_CURSOR');
      expect(await codes('/processing/jobs/job-1/report?section=sources&position=1.5', 400)).toBe('INVALID_REPORT_CURSOR');
      expect(client.getJobReport).toHaveBeenCalledTimes(6);
    });

    it('serves eight detail readers at once while status and cancellation go on, refuses the ninth at once without Retry-After, and admits the next once a response ends', async () => {
      const pending = [];
      const { app, client } = reportHarness(() => new Promise((resolve) => { pending.push(resolve); }));
      client.snapshots.set('j-status', { id: 'j-status', state: 'running', progress: null, result: null, error: null });
      const server = app.listen(0);
      try {
        const agent = request(server);
        const held = Array.from({ length: 8 }, (_, n) => agent.get(`/processing/jobs/j${n}/report?section=sources`).then((r) => r));
        await vi.waitFor(() => expect(pending).toHaveLength(8));
        // Status and accepted-work control never wait for detail readers.
        const status = await agent.get('/processing/jobs/j-status').expect(200);
        expect(status.body.job).toEqual({ id: 'j-status', state: 'running', progress: null, result: null, error: null });
        await agent.post('/processing/jobs/j-status/cancel').expect(409);
        expect(client.cancel).toHaveBeenCalledWith('j-status');
        const refused = await agent.get('/processing/jobs/j8/report?section=sources').expect(503);
        expect(refused.body.error.code).toBe('PROCESSING_REPORT_BUSY');
        expect(refused.headers['retry-after']).toBeUndefined();
        expect(client.getJobReport).toHaveBeenCalledTimes(8);
        pending.shift()(served());
        expect((await held[0]).status).toBe(200);
        const admitted = agent.get('/processing/jobs/j9/report?section=sources').then((r) => r);
        await vi.waitFor(() => expect(pending).toHaveLength(8));
        for (const resolve of pending.splice(0)) resolve(served());
        expect((await Promise.all([...held.slice(1), admitted])).map((r) => r.status)).toEqual(Array(8).fill(200));
      } finally {
        await new Promise((resolve) => { server.close(resolve); });
      }
    });

    it('keeps an aborted reader and its bytes charged until its native retrieval settles, never writes to it, and releases each charge once', async () => {
      // Retention under a non-draining Linux socket is checked over a real
      // socket by the work package's transport check: on this host the
      // loopback socket accepts any body at once, so a response finishes as
      // soon as it is written.
      const ledger = createResponseLedger();
      const waiting = new Map();
      const client = nativeClient();
      client.getJobReport = vi.fn((id) => new Promise((resolve, reject) => { waiting.set(id, { resolve, reject }); }));
      const listening = createHarness({ processingClient: client, responseLedger: ledger }).app.listen(0);
      const { port } = listening.address();
      const write = vi.spyOn(http.ServerResponse.prototype, 'write');
      const idle = { readers: 0, bytes: 0, responses: 0 };
      const full = { readers: 8, bytes: 8 * REPORT_PAGE_RESPONSE_BYTES, responses: 8 };
      try {
        const agent = request(listening);
        const readers = Array.from({ length: 8 }, (_, n) => stalled(port, `/processing/jobs/d${n}/report?section=sources`));
        await vi.waitFor(() => expect(waiting.size).toBe(8));
        expect(ledger.usage).toEqual(full);
        // Its client goes away before the worker answered: the retrieval
        // still owns its exchange, so its reader and bytes stay charged.
        readers[0].abort();
        readers[1].abort();
        await new Promise((resolve) => { setTimeout(resolve, 50); });
        expect(ledger.usage).toEqual(full);
        const ninth = await agent.get('/processing/jobs/d8/report?section=sources').expect(503);
        expect(ninth.body.error.code).toBe('PROCESSING_REPORT_BUSY');
        expect(waiting.has('d8')).toBe(false);
        // The aborted retrieval settles with its page: dropped unwritten,
        // then released once.
        const writes = write.mock.calls.length;
        waiting.get('d0').resolve(served());
        await vi.waitFor(() => expect(ledger.usage.readers).toBe(7));
        expect(write.mock.calls.length).toBe(writes);
        expect(ledger.usage).toEqual({ readers: 7, bytes: 7 * REPORT_PAGE_RESPONSE_BYTES, responses: 7 });
        // One that fails after its client went away is released once too.
        waiting.get('d1').reject(new NativeProcessingError('native_unavailable', 'down'));
        await vi.waitFor(() => expect(ledger.usage.readers).toBe(6));
        expect(write.mock.calls.length).toBe(writes);
        // Later readers are admitted again.
        const later = agent.get('/processing/jobs/d9/report?section=sources').then((r) => r);
        await vi.waitFor(() => expect(waiting.has('d9')).toBe(true));
        expect(ledger.usage.readers).toBe(7);
        waiting.get('d9').resolve(served());
        expect((await later).status).toBe(200);
        // The rest finish (finish and close both follow): released once each.
        for (let n = 2; n < 8; n += 1) waiting.get(`d${n}`).resolve(served());
        expect(await Promise.all(readers.slice(2).map((reader) => reader.started))).toEqual(Array(6).fill(200));
        await Promise.all(readers.slice(2).map((reader) => reader.resume()));
        await vi.waitFor(() => expect(ledger.usage).toEqual(idle));
        await settle();
        expect(ledger.usage).toEqual(idle);
      } finally {
        write.mockRestore();
        await new Promise((resolve) => { listening.close(resolve); });
      }
    });

    it('keeps a reader charged through its response once its page arrived, and through a refusal it answers', async () => {
      const ledger = createResponseLedger();
      const waiting = new Map();
      const client = nativeClient();
      client.getJobReport = vi.fn((id) => new Promise((resolve, reject) => { waiting.set(id, { resolve, reject }); }));
      const listening = createHarness({ processingClient: client, responseLedger: ledger }).app.listen(0);
      const { port } = listening.address();
      try {
        const refused = stalled(port, '/processing/jobs/r1/report?section=sources');
        await vi.waitFor(() => expect(waiting.has('r1')).toBe(true));
        waiting.get('r1').reject(new NativeProcessingError('report_expired', 'gone'));
        expect(await refused.started).toBe(410);
        await refused.resume();
        await vi.waitFor(() => expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 }));
        const page = stalled(port, '/processing/jobs/r2/report?section=sources');
        await vi.waitFor(() => expect(waiting.has('r2')).toBe(true));
        waiting.get('r2').resolve(served());
        expect(await page.started).toBe(200);
        // Its client goes away once the page is being delivered: released
        // once its response has ended (finished or closed).
        page.abort();
        await vi.waitFor(() => expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 }));
      } finally {
        await new Promise((resolve) => { listening.close(resolve); });
      }
    });

    it('charges the status of every job to the shared allowance, and answers one it cannot charge as busy before its text exists', async () => {
      const client = nativeClient();
      const report = { state: 'published', summary: { outputs: 2, identities: { state: 'recorded', count: 2 } }, detail: 'available' };
      const jobs = {
        queued: { state: 'queued' },
        running: { state: 'running', progress: { completed: 1, total: 2 }, planned: { requested: 2 } },
        published: { state: 'succeeded', report, planned: { requested: 2 } },
        unpublished: { state: 'succeeded', report: null },
        renamed: { state: 'succeeded', result: { result: { requestedCount: 1, changedCount: 1 }, refreshUrl: '/projects/1/assets' } },
        failed: { state: 'failed', error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } },
        cancelled: { state: 'cancelled' },
      };
      for (const [id, fields] of Object.entries(jobs)) {
        client.snapshots.set(id, { id, progress: null, result: null, error: null, ...fields });
      }
      // An allowance already full: nothing within it can be admitted now.
      const full = createResponseLedger({ bytes: 1 });
      const stringify = vi.spyOn(JSON, 'stringify');
      try {
        const { app } = createHarness({ processingClient: client, responseLedger: full });
        for (const id of Object.keys(jobs)) {
          const busy = await request(app).get(`/processing/jobs/${id}`).expect(503);
          expect(busy.body.error.code, id).toBe('PROCESSING_STATUS_BUSY');
          expect(busy.headers['retry-after'], id).toBeUndefined();
        }
        expect(stringify.mock.calls.every(([value]) => value?.ok === false)).toBe(true);
      } finally {
        stringify.mockRestore();
      }
      const ledger = createResponseLedger();
      const { app } = createHarness({ processingClient: client, responseLedger: ledger });
      for (const [id, { report: own, planned, ...fields }] of Object.entries(jobs)) {
        expect((await request(app).get(`/processing/jobs/${id}`).expect(200)).body.job, id).toEqual({
          id, progress: null, result: null, error: null, ...fields, ...(own ? { report: own } : {}), ...(planned ? { planned } : {}),
        });
      }
      await vi.waitFor(() => expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 }));
    });

    it('serves the identities section as the worker encoded it, full-width identities and roles byte for byte', async () => {
      const identities = {
        section: 'identities', total: 3, next: null, summary: { outputs: 2, identities: { state: 'recorded', count: 3 } },
        items: [
          { ordinal: 0, role: 'artifact', entity_id: 1 },
          { ordinal: 0, role: 'asset', entity_id: 2 },
          { ordinal: 2, role: 'artifact', entity_id: 3 },
        ],
      };
      // Beyond 2^53: written as the worker wrote it, never parsed here.
      const text = JSON.stringify(identities).replace('"entity_id":3', '"entity_id":9223372036854775807');
      const { app, client } = reportHarness(async (id, { section }) => ({
        section, total: 3, next: null, summary: identities.summary, body: Buffer.from(text),
      }));
      const page = await request(app).get('/processing/jobs/job-1/report?section=identities').expect(200);
      expect(page.text).toBe(`{"ok":true,"report":${text}}`);
      expect(page.text).toContain('"entity_id":9223372036854775807');
      expect(client.getJobReport).toHaveBeenCalledWith('job-1', { section: 'identities', cursor: null });
      await request(app).get('/processing/jobs/job-1/report?section=identities&position=1&offset=0').expect(200);
      expect(client.getJobReport).toHaveBeenLastCalledWith('job-1', { section: 'identities', cursor: { position: 1, offset: 0 } });
      for (const section of ['identity', 'Identities', '']) {
        const refused = await request(app).get(`/processing/jobs/job-1/report?section=${section}`).expect(400);
        expect(refused.body.error.code).toBe('INVALID_REPORT_SECTION');
        expect(refused.body.error.message).toBe('section must be sources, artifacts, members, identities or diagnostics.');
      }
      for (const section of ['sources', 'artifacts', 'members', 'diagnostics']) {
        await request(app).get(`/processing/jobs/job-1/report?section=${section}`).expect(200);
      }
      expect(client.getJobReport).toHaveBeenCalledTimes(6);
    });

    it('releases a detail charge when the worker refuses or is unavailable', async () => {
      const { app, client } = reportHarness(async (id) => {
        if (id === 'down') throw new NativeProcessingError('native_unavailable', 'down');
        throw new NativeProcessingError('report_unavailable', 'none');
      });
      for (let n = 0; n < 3 * REPORT_READERS; n += 1) {
        await request(app).get('/processing/jobs/none/report?section=sources').expect(404);
        await request(app).get('/processing/jobs/down/report?section=sources').expect(503);
      }
      expect(client.getJobReport).toHaveBeenCalledTimes(6 * REPORT_READERS);
    });

    it('charges each response once within the combined allowance, never beyond it, and releases it exactly once', () => {
      const ledger = createResponseLedger({ bytes: 3 * REPORT_PAGE_RESPONSE_BYTES, readers: 2 });
      const permits = [ledger.admitDetail(), ledger.admitDetail()];
      expect(permits.every(Boolean)).toBe(true);
      expect(ledger.admitDetail()).toBeNull();
      const status = ledger.admitStatus(1000);
      expect(status.bytes).toBe(statusResponseBytes(1000));
      expect(statusResponseBytes(1000)).toBe(5 * 1000 + RESPONSE_METADATA_BYTES);
      expect(ledger.usage).toEqual({ readers: 2, bytes: 2 * REPORT_PAGE_RESPONSE_BYTES + statusResponseBytes(1000), responses: 3 });
      expect(ledger.admitStatus(REPORT_PAGE_RESPONSE_BYTES)).toBeNull();
      permits[0].release();
      permits[0].release();
      status.release();
      status.release();
      expect(ledger.usage).toEqual({ readers: 1, bytes: REPORT_PAGE_RESPONSE_BYTES, responses: 1 });
      permits[1].release();
      // Nothing is admitted beyond the allowance, even with nothing charged.
      expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 });
      expect(ledger.admitStatus(10 * REPORT_PAGE_RESPONSE_BYTES)).toBeNull();
      expect(createResponseLedger().admitStatus(RESPONSE_BYTES)).toBeNull();
      expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 });
      expect(RESPONSE_BYTES).toBe(2 * 1024 * 1024);
      expect(REPORT_READERS * REPORT_PAGE_RESPONSE_BYTES).toBeLessThanOrEqual(RESPONSE_BYTES);
    });

    it('bounds a status value\'s serialized bytes from above without serializing it, and bounds only plain JSON', () => {
      const values = [
        null, true, 0, -1.7976931348623157e308, 5e-324, Number.MAX_SAFE_INTEGER, '', 'plain', 'é✓𝄞', '\u0000\u001f"\\',
        '\ud800 lone', { a: [1, { b: 'c' }], 'ké"y': null, skipped: undefined },
        { state: 'published', summary: { outputs: 2, counts: { published: 1 }, identities: { state: 'recorded', count: 3 } }, detail: 'available' },
      ];
      for (const value of values) {
        const actual = Buffer.byteLength(JSON.stringify(value) ?? '');
        expect(jsonBound(value), JSON.stringify(value)).toBeGreaterThanOrEqual(actual);
      }
      expect(() => jsonBound(new Date(0))).toThrow(TypeError);
      expect(() => jsonBound({ toJSON: () => 'x' })).toThrow(TypeError);
      expect(() => jsonBound(new Map())).toThrow(TypeError);
      expect(() => jsonBound(() => 1)).toThrow(TypeError);
    });

    it('presents a report summary only where one was published, and a job without one exactly as before', async () => {
      const { app, client } = reportHarness(async () => served());
      const summary = { outputs: 2, identities: { state: 'recorded', count: 2 } };
      client.snapshots.set('plain', { id: 'plain', state: 'succeeded', progress: null, result: { a: 1 }, error: null, report: null, presentation: 'result' });
      client.snapshots.set('reported', {
        id: 'reported', state: 'succeeded', progress: null, result: null, error: null,
        report: { state: 'published', summary, detail: 'expired' }, presentation: 'report',
      });
      expect((await request(app).get('/processing/jobs/plain').expect(200)).body.job)
        .toEqual({ id: 'plain', state: 'succeeded', progress: null, result: { a: 1 }, error: null });
      expect((await request(app).get('/processing/jobs/reported').expect(200)).body.job.report)
        .toEqual({ state: 'published', summary, detail: 'expired' });
    });
  });
});
