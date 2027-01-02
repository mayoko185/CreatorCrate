import { describe, expect, it, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository, createProjectService } from './helpers/project-records.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { createAssetProcessingScopeService } from '../src/services/asset-processing-scope-service.js';
import { createAssetProcessingPlanner as createAssetProcessingPlannerRaw } from '../src/services/asset-processing-planner.js';
import { createPngChunk, PNG_SIGNATURE } from '../src/services/workflow-prompt-editor.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { openTestDatabase } from './helpers/database.js';
import { processingServicesOf } from './helpers/processing-configuration.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { assetCategoriesOf, createAssetCategoryRepository } from './helpers/category-records.js';

function createAssetProcessingPlanner(dependencies) {
  const planner = createAssetProcessingPlannerRaw(dependencies);
  const planWatermark = planner.planWatermark.bind(planner);
  const renderWatermarkPreview = planner.renderWatermarkPreview.bind(planner);
  return {
    ...planner,
    planWatermark(projectId, scope, options = {}) {
      const outputCategorySlug = options.mode === 'social' ? 'wm-lq' : 'wm';
      return planWatermark(projectId, scope, { outputCategorySlug, ...options });
    },
    renderWatermarkPreview(projectId, scope, options = {}) {
      const outputCategorySlug = options.mode === 'social' ? 'wm-lq' : 'wm';
      return renderWatermarkPreview(projectId, scope, { outputCategorySlug, ...options });
    },
  };
}

function projectInput() {
  return {
    title: 'Processing Planner Project',
    description: '',
    notes: '',
    status: 'tbd',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
  };
}

async function imageBuffer(format = 'png', width = 40, height = 24) {
  const image = sharp({
    create: {
      width,
      height,
      channels: 4,
      background: { r: 80, g: 120, b: 180, alpha: 1 },
    },
  });
  return format === 'jpg'
    ? image.jpeg({ quality: 85 }).toBuffer()
    : image[format]().toBuffer();
}

function textChunk(key, value) {
  return createPngChunk('tEXt', Buffer.concat([
    Buffer.from(key, 'latin1'),
    Buffer.from([0]),
    Buffer.from(value, 'utf8'),
  ]));
}

function promptPng(key, value) {
  return Buffer.concat([
    PNG_SIGNATURE,
    createPngChunk('IHDR', Buffer.alloc(13)),
    textChunk(key, value),
    createPngChunk('IEND'),
  ]);
}

function comfyWorkflow() {
  return JSON.stringify({
    '1': {
      class_type: 'KSampler',
      inputs: { positive: ['2', 0], negative: ['3', 0] },
    },
    '2': {
      class_type: 'CLIPTextEncode',
      inputs: { text: 'portrait subject' },
    },
    '3': {
      class_type: 'CLIPTextEncode',
      inputs: { text: 'blurry' },
    },
  });
}

function sha256(buffer) {
  return createHash('sha256').update(buffer).digest('hex');
}

function snapshotTree(root) {
  const entries = [];
  function visit(directory, relativeDirectory) {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const relativePath = relativeDirectory
        ? `${relativeDirectory}/${entry.name}`
        : entry.name;
      const absolutePath = path.join(directory, entry.name);
      const stats = fs.lstatSync(absolutePath);
      if (entry.isDirectory()) {
        entries.push(['directory', relativePath]);
        visit(absolutePath, relativePath);
      } else if (entry.isFile()) {
        entries.push([
          'file',
          relativePath,
          stats.size,
          stats.mtimeMs,
          sha256(fs.readFileSync(absolutePath)),
        ]);
      } else {
        entries.push(['other', relativePath, stats.mode]);
      }
    }
  }
  visit(root, '');
  return entries;
}

function snapshotDatabase(db) {
  return {
    assets: db.prepare('SELECT * FROM assets ORDER BY id').all(),
    releaseAssets: db.prepare('SELECT * FROM release_assets ORDER BY release_id, asset_id').all(),
  };
}

describe('asset processing planner', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepository;
  let assetRepository;
  let categoryRepository;
  let assetCategoryService;
  let projectService;
  let scopeService;
  let planner;
  let plannerDependencies;
  let project;
  let projectDir;
  let finalCategory;
  let wmCategory;
  let watermarkPath;
  let baseImage;
  let sharpInputs;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-planner-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepository = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    categoryRepository = createAssetCategoryRepository(db);
    assetCategoryService = assetCategoriesOf(db);
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    project = projectService.create(projectInput());
    projectDir = resolveProjectDir(projectsRoot, project.project_dir);
    finalCategory = categoryRepository.listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'final');
    wmCategory = categoryRepository.listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'wm');
    baseImage = await imageBuffer();
    watermarkPath = path.join(tmpDir, 'trusted-watermark.png');
    fs.writeFileSync(watermarkPath, await sharp({
      create: {
        width: 12,
        height: 8,
        channels: 4,
        background: { r: 255, g: 255, b: 255, alpha: 1 },
      },
    }).png().toBuffer());
    scopeService = createAssetProcessingScopeService({ reads: catalogueReadsOf(db).assets });
    sharpInputs = [];
    plannerDependencies = {
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      scopeService,
      reads: catalogueReadsOf(db).assets,
      projectsRoot,
      watermarkPath,
      watermarkRoot: tmpDir,
      sharpImplementation: (input, ...rest) => {
        sharpInputs.push(input);
        return sharp(input, ...rest);
      },
    };
    planner = createAssetProcessingPlanner(plannerDependencies);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function writeAsset(relativePath, buffer = baseImage, mimeType = null) {
    const normalized = relativePath.replace(/\\/g, '/');
    const filename = path.posix.basename(normalized);
    const absolutePath = path.join(projectDir, ...normalized.split('/'));
    fs.mkdirSync(path.dirname(absolutePath), { recursive: true });
    fs.writeFileSync(absolutePath, buffer);
    const stats = fs.statSync(absolutePath);
    const extension = filename.slice(filename.lastIndexOf('.') + 1).toLowerCase();
    return assetRepository.upsert(project.id, normalized, {
      categoryId: normalized.toLowerCase().startsWith('final/') ? finalCategory.id : null,
      nestedPath: '',
      filename,
      extension,
      mimeType: mimeType || (extension === 'jpg' || extension === 'jpeg' ? 'image/jpeg' : `image/${extension}`),
      sizeBytes: stats.size,
      modifiedAt: stats.mtime.toISOString(),
    });
  }

  function addPublishedRelease(assetId) {
    const releaseId = db.prepare(`
      INSERT INTO releases (project_id, title, description, notes, planned_date,
                            published_date, patreon_url, archived_at)
      VALUES (?, 'Published', '', '', NULL, '2026-01-01', NULL, NULL)
      RETURNING id
    `).get(project.id).id;
    db.prepare(`
      INSERT INTO release_assets (release_id, asset_id, role, sort_order)
      VALUES (?, ?, 'attachment', 0)
    `).run(releaseId, assetId);
  }

  function setWatermarkProvenance(asset, source, mode, digest) {
    db.prepare(`
      UPDATE assets
      SET generated_by = 'watermark',
          generated_source_asset_id = ?,
          generated_source_relative_path = ?,
          generated_mode = ?,
          generated_variant = 'unresized',
          generated_output_sha256 = ?
      WHERE id = ?
    `).run(source.id, source.relative_path, mode, digest, asset.id);
  }

  it('skips supported WebM/MP4 videos in every image operation without decoding them', async () => {
    const image = writeAsset('Final/still.png');
    const videoBytes = Buffer.from('not-an-image-video-bytes');
    const webm = writeAsset('Final/clip.webm', videoBytes, 'video/webm');
    const mp4 = writeAsset('Final/clip.mp4', videoBytes, 'video/mp4');
    const videoIds = [webm.id, mp4.id];
    const scope = { type: 'selected', assetIds: [image.id, ...videoIds] };
    const expectVideosSkipped = (plan) => {
      for (const assetId of videoIds) {
        expect(plan.items.find((item) => item.assetId === assetId)).toMatchObject({
          eligible: false,
          status: 'skipped',
          operationEligibility: 'unsupported',
          reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
          plannedDestination: null,
        });
      }
    };

    const convert = await planner.planConvert(project.id, scope, { format: 'webp', originalHandling: 'keep' });
    expectVideosSkipped(convert);
    expect(convert.items.find((item) => item.assetId === image.id)).toMatchObject({ eligible: true, status: 'ready' });
    expect(convert.counts).toMatchObject({ total: 3, eligible: 1, skipped: 2 });

    const watermark = await planner.planWatermark(project.id, scope, {
      mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
    });
    expectVideosSkipped(watermark);
    expect(watermark.items.find((item) => item.assetId === image.id)).toMatchObject({ eligible: true });

    expectVideosSkipped(await planner.planWorkflowPromptEdit(project.id, scope, {
      positive: { rules: [{ type: 'append', text: ', detailed' }] },
      negative: { rules: [] },
    }));
    expectVideosSkipped(await planner.planArchives(project.id, scope, { archiveFormat: '7z', makeCbz: false, setName: 'Set' }));

    // Video-only selections have no eligible image work at all.
    const videoOnly = await planner.planConvert(project.id, { type: 'selected', assetIds: videoIds }, {
      format: 'png', originalHandling: 'keep',
    });
    expectVideosSkipped(videoOnly);
    expect(videoOnly.counts).toMatchObject({ total: 2, eligible: 0, skipped: 2 });

    // The spy is live (the PNG was inspected), and no video bytes ever reached it.
    expect(sharpInputs.length).toBeGreaterThan(0);
    expect(sharpInputs.some((input) => Buffer.isBuffer(input) && input.equals(videoBytes))).toBe(false);
    expect(sharpInputs.some((input) => typeof input === 'string' && /\.(?:webm|mp4)$/i.test(input))).toBe(false);

  });

  it('plans Convert across selected and directory scopes without mutation', async () => {
    const png = writeAsset('Final/render.png');
    const jpg = writeAsset('Final/photo.jpg');
    const bmp = writeAsset('Final/bitmap.bmp');
    const gif = writeAsset('Final/animation.gif');
    const nested = writeAsset('Final/nested/deep.webp');
    const unsupported = writeAsset('Final/readme.txt', Buffer.from('text'));
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const selectedPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [png.id, jpg.id, bmp.id, gif.id, unsupported.id],
    }, { format: 'webp', originalHandling: 'keep' });
    const directoryPlan = await planner.planConvert(project.id, {
      type: 'directory',
      relativePath: 'Final',
      recursive: false,
    }, { format: 'webp', originalHandling: 'keep' });
    const recursivePlan = await planner.planConvert(project.id, {
      type: 'directory',
      relativePath: 'Final',
      recursive: true,
    }, { format: 'webp', originalHandling: 'keep' });

    expect(selectedPlan.operation).toBe('convert');
    expect(selectedPlan.assetIds).toEqual([png.id, jpg.id, bmp.id, gif.id, unsupported.id]);
    expect(selectedPlan.options.quality).toBe(85);
    expect(selectedPlan.counts).toMatchObject({ total: 5, eligible: 4, skipped: 1, changed: 4 });
    expect(selectedPlan.items.find((item) => item.assetId === unsupported.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(selectedPlan.items.find((item) => item.assetId === png.id)).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'Final/render.webp',
        action: 'create-output',
      },
    });
    expect(directoryPlan.assetIds).toEqual(directoryPlan.items.map((item) => item.assetId));
    expect(directoryPlan.items.map((item) => item.relativePath)).toEqual([
      'Final/animation.gif',
      'Final/bitmap.bmp',
      'Final/photo.jpg',
      'Final/readme.txt',
      'Final/render.png',
    ]);
    expect(recursivePlan.items.some((item) => item.assetId === nested.id)).toBe(true);
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  it('plans Convert same-extension re-encode, move/delete guards, and collisions', async () => {
    const same = writeAsset('Final/in-place.png');
    const move = writeAsset('Final/move.png');
    const deleteSource = writeAsset('Final/protected.png');
    const collisionPng = writeAsset('Final/collision.png');
    const collisionJpg = writeAsset('Final/collision.jpg');
    writeAsset('Final/existing.webp');
    addPublishedRelease(deleteSource.id);

    const samePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [same.id],
    }, { format: 'png', originalHandling: 'keep' });
    const blockedPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [same.id],
    }, { format: 'png', originalHandling: 'move' });
    const movePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [move.id],
    }, { format: 'webp', originalHandling: 'move' });
    const deletePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [deleteSource.id],
    }, { format: 'webp', originalHandling: 'delete' });
    const collisionPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [collisionPng.id, collisionJpg.id],
    }, { format: 'webp', originalHandling: 'keep' });

    expect(samePlan.items[0]).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'Final/in-place.png',
        action: 'reencode-in-place',
        sameExtension: true,
      },
    });
    expect(blockedPlan.items[0]).toMatchObject({ status: 'blocked', reasonCode: 'INVALID_ORIGINAL_HANDLING' });
    expect(movePlan.items[0]).toMatchObject({
      status: 'ready',
      sourceAction: { type: 'move', destinationRelativePath: 'Final/originals/move.png' },
    });
    expect(deletePlan.items[0]).toMatchObject({ status: 'blocked', reasonCode: 'PUBLISHED_RELEASE_PROTECTED' });
    expect(collisionPlan.items).toEqual(expect.arrayContaining([
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
    ]));
  });

  it('plans Workflow Prompt Editor changes, no-ops, missing metadata, and corrupt PNGs per item', async () => {
    const comfy = writeAsset('Final/comfy.png', promptPng('workflow', comfyWorkflow()));
    const parameters = writeAsset(
      'Final/a1111.png',
      promptPng('parameters', 'Positive prompt: sunset\nNegative prompt: blurry\nSteps: 20'),
    );
    const noWorkflow = writeAsset('Final/no-workflow.png', promptPng('comment', 'plain image'));
    const unchanged = writeAsset('Final/unchanged.png', promptPng('parameters', 'Positive prompt: sunset'));
    const corrupt = writeAsset('Final/corrupt.png', Buffer.from('not a png'));
    const jpg = writeAsset('Final/not-eligible.jpg');
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const plan = await planner.planWorkflowPromptEdit(project.id, {
      type: 'mixed',
      entries: [
        { type: 'asset', assetId: comfy.id },
        { type: 'directory', relativePath: 'Final', recursive: false },
      ],
    }, {
      positive: { rules: [{ type: 'replace', search: 'portrait', replacement: 'landscape' }] },
      negative: { rules: [{ type: 'append', text: ', low quality' }] },
    });
    const unchangedPlan = await planner.planWorkflowPromptEdit(project.id, {
      type: 'selected',
      assetIds: [unchanged.id],
    }, { positive: { rules: [{ type: 'replace', search: 'missing', replacement: 'still missing' }] } });

    expect(plan.operation).toBe('workflowPromptEdit');
    expect(plan.items.find((item) => item.assetId === comfy.id)).toMatchObject({
      status: 'ready',
      metadataKey: 'workflow',
      beforePositive: 'portrait subject',
      afterPositive: 'landscape subject',
      beforeNegative: 'blurry',
      afterNegative: 'blurry, low quality',
      positiveChanged: true,
      negativeChanged: true,
    });
    expect(plan.items.find((item) => item.assetId === parameters.id)).toMatchObject({
      status: 'ready',
      metadataKey: 'parameters',
      beforePositive: 'sunset',
      afterPositive: 'sunset',
      beforeNegative: 'blurry',
      afterNegative: 'blurry, low quality',
    });
    expect(plan.items.find((item) => item.assetId === noWorkflow.id)).toMatchObject({
      status: 'blocked',
      reasonCode: 'NO_WORKFLOW_METADATA',
    });
    expect(unchangedPlan.items[0]).toMatchObject({
      status: 'unchanged',
      reasonCode: 'NO_PROMPT_CHANGES',
      metadataKey: 'parameters',
    });
    expect(plan.items.find((item) => item.assetId === corrupt.id)).toMatchObject({
      status: 'error',
      reasonCode: 'MALFORMED_PNG',
    });
    expect(plan.items.find((item) => item.assetId === jpg.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  it('accepts all seeded Workflow presets through the planner execution entry point', async () => {
    const source = writeAsset('Final/preset-workflow.png', promptPng('workflow', comfyWorkflow()));
    const presetService = processingServicesOf(db).presets;

    const plans = await Promise.all((await presetService.listPresets({ operationType: 'workflow-prompt' })).map(async (preset) => {
      const resolved = await presetService.resolvePresetForExecution(preset.id);
      return planner.planWorkflowPromptEdit(project.id, { type: 'selected', assetIds: [source.id] }, resolved.options);
    }));
    const benji = plans.find((plan) => plan.items[0].afterNegative === 'extra abs, blurry');

    expect(plans).toHaveLength(5);
    expect(plans).toEqual(expect.arrayContaining([
      expect.objectContaining({ operation: 'workflowPromptEdit' }),
    ]));
    expect(benji.items[0]).toMatchObject({ status: 'ready', afterNegative: 'extra abs, blurry' });
    await expect(planner.planWorkflowPromptEdit(project.id, { type: 'selected', assetIds: [source.id] }, {
      positive: [], negative: { rules: [] },
    })).rejects.toMatchObject({ code: 'INVALID_PROMPT_RULES' });
  });

  // A preset carries only the runtime Watermark selection. The planner reads that Watermark as
  // it is now for native processing, so a valid PNG replaced since the last Scan needs no rescan.
  it('plans a seeded Watermark preset with a valid PNG replaced since the last Scan', async () => {
    const source = writeAsset('Final/preset-watermark.png', await imageBuffer('png', 100, 60));
    const services = processingServicesOf(db);
    const watermarkService = services.watermarks({ projectsRoot });
    const watermarkFile = path.join(projectsRoot, 'watermarks', 'badge.png');
    fs.mkdirSync(path.dirname(watermarkFile), { recursive: true });
    fs.writeFileSync(watermarkFile, fs.readFileSync(watermarkPath));
    await watermarkService.scanWatermarks();
    const [{ id: watermarkId }] = await watermarkService.listWatermarks();
    const presetService = services.presets;
    const patreon = (await presetService.listPresets({ operationType: 'watermark' }))
      .find(({ systemKey }) => systemKey === 'watermark-patreon');
    const { options: resolvedOptions } = await presetService.resolvePresetForExecution(patreon.id, { watermarkId });
    const presetOptions = () => structuredClone(resolvedOptions);
    const scope = { type: 'selected', assetIds: [source.id] };
    const presetPlanner = createAssetProcessingPlanner({ ...plannerDependencies, watermarkService });

    fs.writeFileSync(watermarkFile, await imageBuffer('png', 10, 6));
    expect(presetOptions()).toMatchObject({ mode: 'patreon', watermarkId });
    expect((await presetPlanner.planWatermark(project.id, scope, presetOptions())).items[0])
      .toMatchObject({ assetId: source.id, status: 'ready' });
    expect(await presetPlanner.renderWatermarkPreview(project.id, scope, presetOptions()))
      .toMatchObject({ eligibleCount: 1 });

    // The planner refuses a selected Watermark that is not a PNG or is missing.
    fs.writeFileSync(watermarkFile, 'GIF89a not a PNG');
    await expect(presetPlanner.renderWatermarkPreview(project.id, scope, presetOptions()))
      .rejects.toMatchObject({ code: 'WATERMARK_FILE_INVALID' });
    fs.rmSync(watermarkFile);
    await expect(presetPlanner.planWatermark(project.id, scope, presetOptions()))
      .rejects.toMatchObject({ code: 'WATERMARK_FILE_INVALID' });
  });

  it('plans Watermark outputs, ownership, deletion protection, and geometry without writing', async () => {
    const patreon = writeAsset('Final/patreon.png', await imageBuffer('png', 100, 60));
    const social = writeAsset('Final/social.png', await imageBuffer('png', 100, 60));
    const unsupported = writeAsset('Final/source.txt', Buffer.from('not an image'));
    const safeSource = writeAsset('Final/safe.png');
    const safeOutputBuffer = await imageBuffer();
    const safeOutput = writeAsset('wm/safe_wm.png', safeOutputBuffer);
    db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', safeOutput.id);
    setWatermarkProvenance(safeOutput, safeSource, 'patreon', sha256(safeOutputBuffer));
    const missingSource = writeAsset('Final/missing-generated.png');
    const missingOutput = assetRepository.upsert(project.id, 'wm/missing-generated_wm.png', {
      categoryId: wmCategory.id,
      nestedPath: '',
      filename: 'missing-generated_wm.png',
      extension: 'png',
      mimeType: 'image/png',
      sizeBytes: 0,
      modifiedAt: null,
    });
    setWatermarkProvenance(missingOutput, missingSource, 'patreon', 'a'.repeat(64));
    const malformedSource = writeAsset('Final/malformed.png');
    const malformedOutput = writeAsset('wm/malformed_wm.png');
    db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', malformedOutput.id);
    setWatermarkProvenance(malformedOutput, malformedSource, 'patreon', 'not-a-sha256');
    const protectedSource = writeAsset('Final/protected-watermark.png');
    addPublishedRelease(protectedSource.id);
    const foreignSource = writeAsset('Final/foreign.png');
    const foreignDestinationPath = path.join(projectDir, 'wm', 'foreign_wm.png');
    fs.mkdirSync(path.dirname(foreignDestinationPath), { recursive: true });
    fs.writeFileSync(foreignDestinationPath, await imageBuffer());
    const collisionPng = writeAsset('Final/collision.png');
    const collisionJpg = writeAsset('Final/collision.jpg');

    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);
    const patreonPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [patreon.id, unsupported.id, safeSource.id, missingSource.id, malformedSource.id],
    }, { mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false });
    const socialPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [social.id, protectedSource.id],
    }, { mode: 'social', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png' });
    const foreignPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [foreignSource.id],
    }, { mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false });
    const collisionPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [collisionPng.id, collisionJpg.id],
    }, { mode: 'social', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', deleteSource: false });
    await expect(planner.planWatermark(project.id, {
      type: 'selected', assetIds: [patreon.id],
    }, { mode: 'patreon', outputCategorySlug: 'missing-category' }))
      .rejects.toMatchObject({ code: 'OUTPUT_CATEGORY_NOT_FOUND' });
    await expect(planner.planWatermark(project.id, {
      type: 'selected', assetIds: [patreon.id],
    }, { mode: 'patreon', outputCategorySlug: '../outside' }))
      .rejects.toMatchObject({ code: 'INVALID_OUTPUT_CATEGORY' });

    expect(patreonPlan.items.find((item) => item.assetId === patreon.id)).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'wm/patreon_wm.png',
        existsInIndex: false,
        existsOnFilesystem: false,
      },
      sourceAction: { type: 'keep' },
      geometry: {
        output: { width: 100, height: 60 },
        geometry: {
          sourceDimensions: { width: 100, height: 60 },
          compositeDimensions: { width: 100, height: 60 },
          effectiveScale: 0.1,
          scaleBasis: 'window',
          scaleBasisPixels: 60,
        },
      },
    });
    // Recorded as made here and of the recorded size: Core verifies the rest where it replaces it.
    expect(patreonPlan.items.find((item) => item.assetId === safeSource.id)).toMatchObject({
      status: 'ready',
      destinationOwnership: 'creatorcrate-owned-overwrite',
    });
    expect(patreonPlan.items.find((item) => item.assetId === missingSource.id)).toMatchObject({
      status: 'ready',
      destinationOwnership: 'missing-generated-destination',
    });
    expect(patreonPlan.items.find((item) => item.assetId === malformedSource.id)).toMatchObject({
      status: 'conflict',
      reasonCode: 'MALFORMED_PROVENANCE',
    });
    expect(patreonPlan.items.find((item) => item.assetId === unsupported.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(socialPlan.items.find((item) => item.assetId === social.id)).toMatchObject({
      status: 'ready',
      sourceAction: { type: 'delete', destructive: true },
      plannedDestination: { relativePath: 'wm-lq/social_lq_wm.png' },
    });
    expect(socialPlan.items.find((item) => item.assetId === protectedSource.id)).toMatchObject({
      status: 'blocked',
      reasonCode: 'PUBLISHED_RELEASE_PROTECTED',
    });
    expect(foreignPlan.items[0]).toMatchObject({
      status: 'conflict',
      reasonCode: 'DESTINATION_EXISTS',
    });
    expect(collisionPlan.items).toEqual(expect.arrayContaining([
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
    ]));
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  describe('the replacement of an output made here', () => {
    async function writeOwnedWatermarkOutput(name) {
      const source = writeAsset(`Final/${name}.png`);
      const buffer = await imageBuffer();
      const output = writeAsset(`wm/${name}_wm.png`, buffer);
      db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', output.id);
      setWatermarkProvenance(output, source, 'patreon', sha256(buffer));
      const absolutePath = path.join(projectDir, 'wm', `${name}_wm.png`);
      return { source, absolutePath };
    }

    it('is planned for a Watermark without reading what is there, and refused where its size is another', async () => {
      const watermarkReads = [];
      const watermarkService = {
        readForNativePreview(id) {
          watermarkReads.push(id);
          return { watermark: { id }, bytes: fs.readFileSync(watermarkPath) };
        },
      };
      const current = createAssetProcessingPlanner({ ...plannerDependencies, watermarkService });
      const owned = await writeOwnedWatermarkOutput('native');
      db.prepare(`INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
        VALUES (1, 'native', 'wm-native.png', ?, 12, 8)`).run('a'.repeat(64));
      db.prepare("UPDATE assets SET generated_watermark_id = 1 WHERE relative_path = 'wm/native_wm.png'").run();
      const options = {
        mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null,
        deleteSource: false, watermarkId: 1,
      };
      const plannerReads = [];
      const plan = async (overrides = {}) => {
        const readFileSync = vi.spyOn(fs, 'readFileSync');
        try {
          return await current.planWatermark(project.id, { type: 'selected', assetIds: [owned.source.id] }, {
            ...options, ...overrides,
          });
        } finally {
          plannerReads.push(...readFileSync.mock.calls.map(([file]) => file));
          readFileSync.mockRestore();
        }
      };

      // Replaceable, its recorded digest verified when it runs.
      const ready = await plan();
      expect(ready.items[0]).toMatchObject({ status: 'ready', destinationOwnership: 'creatorcrate-owned-overwrite' });
      expect(ready.operationBlockers).toEqual([]);
      expect(watermarkReads).toEqual([1]);
      expect(plannerReads).not.toContain(owned.absolutePath);

      // A recorded size that differs is refused without reading the file.
      fs.appendFileSync(owned.absolutePath, 'x');
      expect((await plan()).items[0]).toMatchObject({ status: 'conflict', reasonCode: 'FOREIGN_DESTINATION' });
      expect(plannerReads).not.toContain(owned.absolutePath);

      // An archive there is replaceable without its content being read, either.
      fs.truncateSync(owned.absolutePath, fs.statSync(owned.absolutePath).size - 1);
      const whole = { deleteSource: true, makeArchives: true, setName: 'Native' };
      const removing = await plan(whole);
      expect(removing).toMatchObject({ operationBlockers: [], items: [{ status: 'ready', destructive: true, sourceAction: { type: 'delete' } }] });
      expect(removing.archives.map(({ relativePath, status, ownership }) => [relativePath, status, ownership])).toEqual([
        ['Native_jpg_q80.zip', 'ready', 'new-artifact'], ['Native_webp_q90.zip', 'ready', 'new-artifact'],
      ]);
      const made = path.join(projectDir, 'Native_jpg_q80.zip');
      fs.writeFileSync(made, 'made before');
      db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, generated_watermark_id, sha256, size_bytes)
        VALUES (?, 'Native_jpg_q80.zip', 'watermark-archive-jpg', 'watermark', 1, ?, 11)`).run(project.id, 'b'.repeat(64));
      const ownershipOf = async (options) => (await plan({ ...whole, ...options })).archives[0].ownership;
      expect(await ownershipOf({})).toBe('replace-disabled');
      expect(await ownershipOf({ replaceExistingArchives: true })).toBe('creatorcrate-owned-replace');
      expect(plannerReads).not.toContain(made);
      fs.appendFileSync(made, 'x');
      expect(await ownershipOf({ replaceExistingArchives: true })).toBe('externally-replaced');
    });

    async function planArchiveReplacement(generatedBy, planFor) {
      const initial = await planFor();
      const target = initial.archives[0];
      expect(target).toMatchObject({ status: 'ready', ownership: 'new-artifact' });
      const absolutePath = path.join(projectDir, ...target.relativePath.split('/'));
      fs.mkdirSync(path.dirname(absolutePath), { recursive: true });
      const bytes = Buffer.from(`previous ${target.kind} archive`);
      fs.writeFileSync(absolutePath, bytes);
      db.prepare(`
        INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
        VALUES (?, ?, ?, ?, ?, ?)
      `).run(project.id, target.relativePath, target.kind, generatedBy, sha256(bytes), bytes.length);
      // Returns the whole plan: an archive conflict must also block the operation.
      const planTarget = async () => {
        const beforeTree = snapshotTree(projectDir);
        const beforeArtifacts = db.prepare('SELECT * FROM generated_artifacts ORDER BY id').all();
        const plan = await planFor();
        expect(snapshotTree(projectDir)).toEqual(beforeTree);
        expect(db.prepare('SELECT * FROM generated_artifacts ORDER BY id').all()).toEqual(beforeArtifacts);
        return { plan, archive: plan.archives.find((archive) => archive.relativePath === target.relativePath) };
      };
      return { absolutePath, relativePath: target.relativePath, planTarget };
    }

    it('is planned for an Archive without reading what is there, and refused where its size is another', async () => {
      const source = writeAsset('Final/native-source.png');
      const mode = { replaceExistingArchives: true };
      // Files the planner itself reads (planTarget's own tree snapshots excluded).
      const plannerReads = [];
      const { absolutePath, relativePath, planTarget } = await planArchiveReplacement('archives', async () => {
        const readFileSync = vi.spyOn(fs, 'readFileSync');
        try {
          return await planner.planArchives(project.id, { type: 'selected', assetIds: [source.id] }, {
            makeArchives: true, replaceExistingArchives: mode.replaceExistingArchives, setName: 'Native Archives',
          });
        } finally {
          plannerReads.push(...readFileSync.mock.calls.map(([file]) => file));
          readFileSync.mockRestore();
        }
      });
      const conflict = (ownership) => ({ status: 'conflict', reasonCode: 'ARCHIVE_DESTINATION_CONFLICT', ownership });

      const ready = await planTarget();
      expect(ready.archive).toMatchObject({ status: 'ready', reasonCode: null, ownership: 'creatorcrate-owned-replace' });
      expect(ready.plan.operationBlockers).toEqual([]);

      mode.replaceExistingArchives = false;
      expect((await planTarget()).archive).toMatchObject(conflict('replace-disabled'));
      mode.replaceExistingArchives = true;

      fs.appendFileSync(absolutePath, 'x');
      const resized = await planTarget();
      expect(resized.archive).toMatchObject(conflict('externally-replaced'));
      expect(resized.plan.operationBlockers).toEqual([expect.objectContaining({ relativePath })]);
      expect(plannerReads).not.toContain(absolutePath);
    });

  });

  it('tells duplicate Archive destinations and members that become one name by the archive they are of', async () => {
    const source = writeAsset('Final/duplicate.png');
    const entry = { archiveFormat: 'zip', imageFormat: 'jpeg' };
    expect((await planner.planArchives(project.id, { type: 'selected', assetIds: [source.id] }, { archives: [entry, entry] })).operationBlockers)
      .toContainEqual(expect.objectContaining({ code: 'INTRA_BATCH_COLLISION', reason: expect.stringContaining('archives[1]') }));
    const other = writeAsset('Final/duplicate.webp');
    expect((await planner.planArchives(project.id, { type: 'selected', assetIds: [source.id, other.id] }, { archives: [entry] })).operationBlockers)
      .toContainEqual(expect.objectContaining({ code: 'ARCHIVE_ENTRY_COLLISION', reason: expect.stringContaining('archives[0]') }));
  });

  it('plans the Archives of a selection and of a whole project with their members, writing nothing', async () => {
    const selected = writeAsset('Final/nested/cover.png');
    writeAsset('Final/other.webp');
    const before = [snapshotTree(projectDir), snapshotDatabase(db)];
    const one = await planner.planArchives(project.id, { type: 'selected', assetIds: [selected.id] }, { archiveFormat: '7z', makeCbz: true, setName: 'Preview' });
    expect(one).toMatchObject({ operation: 'archive', sourceCount: 1, entryCount: 3, counts: { eligible: 1, conflicts: 0 }, operationBlockers: [] });
    expect(one.archives.map((archive) => archive.containerFormat)).toEqual(['7z', '7z', 'zip']);
    expect(one.archives.map((archive) => archive.entryNames)).toEqual([['Final/nested/cover.jpg'], ['Final/nested/cover.webp'], ['Final/nested/cover.jpg']]);
    const whole = await planner.planArchives(project.id, { type: 'directory', relativePath: 'Final', recursive: true }, { makeArchives: true });
    expect([whole.sourceCount, whole.entryCount, whole.archives[0].entryNames]).toEqual([2, 4, ['Final/nested/cover.jpg', 'Final/other.jpg']]);
    expect([snapshotTree(projectDir), snapshotDatabase(db)]).toEqual(before);
  });

  it('previews ZIP and CBZ artifacts without writing them and reports resized-only blockers', async () => {
    const source = writeAsset('Final/sub/archive.png');
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const plan = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
      makeArchives: true, makeCbz: true, setName: 'Preview Set',
    });
    expect(plan.archives).toEqual(expect.arrayContaining([
      expect.objectContaining({ relativePath: 'Preview Set_jpg_q80.zip', entryCount: 1, variants: ['unresized'], status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview Set_webp_q90.zip', entryCount: 1, variants: ['unresized'], status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview Set_jpg_q85.cbz', entryCount: 1, format: 'cbz', status: 'ready' }),
    ]));
    const sevenPlan = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
      makeArchives: true, makeCbz: true, archiveFormat: '7z', setName: 'Preview 7z',
    });
    expect(sevenPlan.archives).toEqual(expect.arrayContaining([
      expect.objectContaining({ relativePath: 'Preview 7z_jpg_q80.7z', format: '7z', entryCount: 1, status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview 7z_webp_q90.7z', format: '7z', entryCount: 1, status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview 7z_jpg_q85.cbz', format: 'cbz', entryCount: 1, status: 'ready' }),
    ]));

    const blocked = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', deleteSource: true,
      maxDimension: 20, makeArchives: true,
    });
    expect(blocked.operationBlockers).toEqual(expect.arrayContaining([
      expect.objectContaining({ code: 'RESIZED_ONLY_ARCHIVE_BLOCKED', preventsSourceDeletion: true }),
    ]));
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });

  it('renders the first canonical Watermark source in memory with the primary resized variant', async () => {
    const first = writeAsset('Final/a-first.png', await imageBuffer('png', 100, 60));
    const second = writeAsset('Final/b-second.png', await imageBuffer('png', 100, 60));
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const preview = await planner.renderWatermarkPreview(project.id, {
      type: 'selected', assetIds: [second.id, first.id],
    }, {
      mode: 'custom', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', maxDimension: 40, deleteSource: false,
    });

    expect(preview).toMatchObject({
      filename: 'b-second.png', eligibleCount: 2, variant: 'resized', contentType: 'image/png', width: 40, height: 24,
    });
    expect(preview.buffer).toBeInstanceOf(Buffer);
    expect(preview.buffer.equals(baseImage)).toBe(false);
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });

  it('prepares the Watermark for plan and Preview with the normalized trimWatermark option', async () => {
    const source = writeAsset('Final/trim-margins.png', await imageBuffer('png', 100, 60));
    // A 10x10 visible square inside a 40x10 canvas: trimming changes the aspect ratio.
    fs.writeFileSync(watermarkPath, await sharp({
      create: { width: 10, height: 10, channels: 4, background: { r: 255, g: 255, b: 255, alpha: 1 } },
    }).extend({ left: 15, right: 15, background: { r: 0, g: 0, b: 0, alpha: 0 } }).png().toBuffer());
    const scope = { type: 'selected', assetIds: [source.id] };
    const options = { mode: 'custom', outputFormat: 'png', deleteSource: false, fixedWatermarkWidthPx: 20 };
    const plannedWatermark = async (extra) => {
      const plan = await planner.planWatermark(project.id, scope, { ...options, ...extra });
      const { width, height } = plan.items[0].geometry.watermark;
      return { width, height };
    };

    expect(await plannedWatermark({})).toEqual({ width: 20, height: 20 });
    expect(await plannedWatermark({ trimWatermark: true })).toEqual({ width: 20, height: 20 });
    expect(await plannedWatermark({ trimWatermark: false })).toEqual({ width: 20, height: 5 });

    const trimmedPreview = await planner.renderWatermarkPreview(project.id, scope, { ...options, trimWatermark: true });
    const untrimmedPreview = await planner.renderWatermarkPreview(project.id, scope, { ...options, trimWatermark: false });
    expect(trimmedPreview).toMatchObject({ width: 100, height: 60 });
    expect(untrimmedPreview).toMatchObject({ width: 100, height: 60 });
    expect(untrimmedPreview.buffer.equals(trimmedPreview.buffer)).toBe(false);
  });

  it('uses the canonical scale map for plan geometry and ignores a historical request ID', async () => {
    const source = writeAsset('Final/managed-scale.png', await imageBuffer('png', 100, 60));
    const scaleMapService = processingServicesOf(db).scaleMaps;
    const canonicalId = db.prepare(`
      UPDATE watermark_scale_maps SET definition_json = '{"100x60":0.35,"default":0.1}'
      WHERE system_key = 'reference-watermark-scale-map' RETURNING id
    `).pluck().get();
    const historicalId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, definition_json)
      VALUES ('Historical map', '{"100x60":0.9,"default":0.1}')
    `).run().lastInsertRowid);
    const managedPlanner = createAssetProcessingPlanner({
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      scopeService, reads: catalogueReadsOf(db).assets, projectsRoot,
      watermarkPath, watermarkRoot: tmpDir, scaleMapService,
    });
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const canonicalRequest = await managedPlanner.planWatermark(project.id, { type: 'selected', assetIds: [source.id] }, {
      mode: 'custom', outputFormat: 'png', deleteSource: false, scaleMapId: canonicalId,
    });
    const historicalRequest = await managedPlanner.planWatermark(project.id, { type: 'selected', assetIds: [source.id] }, {
      mode: 'custom', outputFormat: 'png', deleteSource: false, scaleMapId: historicalId,
    });

    expect(canonicalRequest).not.toHaveProperty('scaleMap');
    expect(canonicalRequest.items[0].geometry.watermark.scale).toBe(0.35);
    expect(historicalRequest.items[0].geometry.watermark.scale).toBe(0.35);
    expect(db.prepare('SELECT definition_json FROM watermark_scale_maps WHERE id = ?').pluck().get(historicalId)).toBe('{"100x60":0.9,"default":0.1}');
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });
});
